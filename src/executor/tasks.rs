//! Task handlers executed by the Executor: text analysis, inspect, shell,
//! search, fingerprint and dialogue.
//!
//! Handlers never finalize the attempt themselves; they return a
//! [`TaskOutcome`] and the orchestrator publishes exactly one report and
//! (when applicable) one snapshot. External modules are called through their
//! public service APIs and their failure statuses are never silently converted
//! into successes.

use super::inspect::{self, InspectBytes};
use super::log::AttemptLog;
use super::prepare::{self, AttemptPaths};
use super::shell;
use super::TaskOutcome;
use crate::config::AppConfig;
use crate::dialogue::DialogueService;
use crate::fingerprint::FingerprintService;
use crate::privacy;
use crate::search::SearchService;
use crate::store::{AttemptExecutionContext, Store};
use crate::types::{
    CapabilitiesView, CapabilityModuleView, DialogueOutcome, DialogueRequest, DialogueStep,
    FingerprintInput, FingerprintResult, FingerprintView, MaterialView, ModuleStatus, ReportStatus,
    SearchOutcome, SearchRequest, SharePolicy, TaskKind, API_VERSION,
};
use crate::util::{new_id, now_rfc3339, sha256_hex, truncate_chars};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tokio_util::sync::CancellationToken;

/// Shared context for one task handler invocation.
pub(crate) struct TaskExec<'a> {
    pub store: &'a Store,
    pub config: &'a AppConfig,
    pub search: &'a SearchService,
    pub dialogue: &'a DialogueService,
    pub fingerprint: &'a FingerprintService,
    pub ctx: &'a AttemptExecutionContext,
    pub paths: &'a AttemptPaths,
    /// Materials actually used by this attempt (sorted by id).
    pub used_materials: &'a [MaterialView],
    pub cancel: &'a CancellationToken,
    pub log: &'a mut AttemptLog,
}

fn failed(summary: impl Into<String>, error: impl Into<String>) -> TaskOutcome {
    TaskOutcome::failed(summary, error)
}

fn cancelled(summary: impl Into<String>, error: impl Into<String>) -> TaskOutcome {
    TaskOutcome::cancelled(summary, error)
}

fn clean_one_line(raw: &str, max_chars: usize) -> String {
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
    truncate_chars(out.trim(), max_chars)
}

/// Dispatch a task by kind. Cancellation is checked before and after the
/// handler; handlers that await external services also race their future
/// against the cancellation token.
pub(crate) async fn execute_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    if tc.cancel.is_cancelled() {
        tc.log.line("[task] 运行已取消，未开始执行任务。");
        return cancelled("任务已取消，未执行。", "任务已取消");
    }
    let kind = tc.ctx.task.kind;
    let outcome = match kind {
        TaskKind::TextAnalysis => text_analysis(tc).await,
        TaskKind::Inspect => inspect_task(tc).await,
        TaskKind::Shell => shell_task(tc).await,
        TaskKind::Search => search_task(tc).await,
        TaskKind::Fingerprint => fingerprint_task(tc).await,
        TaskKind::Dialogue => dialogue_task(tc).await,
    };
    if tc.cancel.is_cancelled() && outcome.status != ReportStatus::Cancelled {
        tc.log
            .line("[task] 执行期间收到取消请求，丢弃未完成的结果并标记为已取消。");
        let mut out = cancelled("任务已取消，运行未完成。", "任务已取消");
        out.known = outcome.known;
        out.unknown = outcome.unknown;
        out.external_calls = outcome.external_calls;
        return out;
    }
    outcome
}

// ---------------------------------------------------------------------------
// text_analysis
// ---------------------------------------------------------------------------

fn resolve_text_target(tc: &TaskExec<'_>) -> Result<String, String> {
    let input = &tc.ctx.task.input;
    if let Some(value) = input.get("material_id") {
        let id = value
            .as_str()
            .ok_or_else(|| "input.material_id 必须是字符串".to_string())?;
        let material = tc
            .ctx
            .materials
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| format!("未找到指定材料：{id}"))?;
        return Ok(material.filename.clone());
    }
    if let Some(value) = input.get("filename") {
        let name = value
            .as_str()
            .ok_or_else(|| "input.filename 必须是字符串".to_string())?;
        if name.trim().is_empty() {
            return Err("input.filename 为空".into());
        }
        if tc.ctx.materials.iter().any(|m| m.filename == name) {
            return Ok(name.to_string());
        }
        match prepare::resolve_file_under_workspace(&tc.paths.workspace_abs, name) {
            Ok(_) => return Ok(name.to_string()),
            Err(_) => return Err(format!("未找到指定文件：{name}")),
        }
    }
    if let Some(req) = tc.ctx.task.requirements.first() {
        return Ok(req.name.clone());
    }
    if let Some(first) = prepare::list_workspace_files(&tc.paths.workspace_abs)
        .into_iter()
        .next()
    {
        return Ok(first);
    }
    Err("工作区中没有可分析的文本文件".into())
}

async fn text_analysis(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let mode = match tc.ctx.task.input.get("mode") {
        Some(Value::String(value)) => value.trim().to_ascii_lowercase(),
        Some(Value::Null) | None => {
            let err = "缺少分析模式：input.mode 必须为 lines、token_frequencies 或 distinct";
            tc.log.line(&format!("[text_analysis] 失败：{err}"));
            return failed("文本分析失败：缺少分析模式。", err);
        }
        Some(_) => {
            let err = "input.mode 必须是字符串（lines、token_frequencies 或 distinct）";
            tc.log.line(&format!("[text_analysis] 失败：{err}"));
            return failed("文本分析失败：分析模式不合法。", err);
        }
    };
    if !matches!(mode.as_str(), "lines" | "token_frequencies" | "distinct") {
        let err =
            format!("不支持的文本分析模式：{mode}（支持 lines、token_frequencies、distinct）");
        tc.log.line(&format!("[text_analysis] 失败：{err}"));
        return failed(format!("文本分析失败：{err}"), err);
    }

    let target = match resolve_text_target(tc) {
        Ok(target) => target,
        Err(err) => {
            tc.log.line(&format!("[text_analysis] 失败：{err}"));
            return failed(format!("文本分析失败：{err}"), err);
        }
    };
    tc.log
        .line(&format!("[text_analysis] 目标文件：{target}，模式：{mode}"));
    tc.log.line(&format!(
        "[text_analysis] 工作区：{}",
        tc.paths.workspace_rel
    ));

    let text = match prepare::read_workspace_text(&tc.paths.workspace_abs, &target) {
        Ok(text) => text,
        Err(err) => {
            tc.log.line(&format!("[text_analysis] 读取失败：{err}"));
            return failed(format!("文本分析失败：{err}"), err);
        }
    };
    if tc.cancel.is_cancelled() {
        return cancelled("任务已取消，文本分析未完成。", "任务已取消");
    }

    match prepare::analyze_text(&mode, &target, &text) {
        Ok((known, summary)) => {
            tc.log.line(&format!(
                "[text_analysis] 读取完成：{} 字符",
                text.chars().count()
            ));
            for entry in &known {
                tc.log.line(&format!("[text_analysis] {entry}"));
            }
            tc.log.line(&format!("[text_analysis] 完成：{summary}"));
            TaskOutcome {
                status: ReportStatus::Completed,
                summary,
                known,
                ..TaskOutcome::empty()
            }
        }
        Err(err) => {
            tc.log.line(&format!("[text_analysis] 失败：{err}"));
            failed(format!("文本分析失败：{err}"), err)
        }
    }
}

// ---------------------------------------------------------------------------
// inspect
// ---------------------------------------------------------------------------

fn latest_materials(materials: &[MaterialView]) -> Vec<MaterialView> {
    prepare::latest_per_filename(materials)
}

fn select_inspect_targets(tc: &TaskExec<'_>) -> Result<Vec<MaterialView>, String> {
    let input = &tc.ctx.task.input;
    match input.get("material_ids") {
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err("input.material_ids 为空，没有可检查的材料".into());
            }
            let mut out: Vec<MaterialView> = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for item in items {
                let id = item
                    .as_str()
                    .ok_or_else(|| "input.material_ids 必须是字符串数组".to_string())?;
                let material = tc
                    .ctx
                    .materials
                    .iter()
                    .find(|m| m.id == id)
                    .ok_or_else(|| format!("未找到指定材料：{id}"))?;
                if seen.insert(material.id.clone()) {
                    out.push(material.clone());
                }
            }
            Ok(out)
        }
        Some(Value::Null) | None => {
            let mut out: Vec<MaterialView> = tc.used_materials.to_vec();
            if out.is_empty() {
                out = latest_materials(&tc.ctx.materials);
            }
            out.sort_by(|a, b| a.id.cmp(&b.id));
            out.dedup_by(|a, b| a.id == b.id);
            if out.is_empty() {
                Err("没有可检查的材料".into())
            } else {
                Ok(out)
            }
        }
        Some(_) => Err("input.material_ids 必须是字符串数组".into()),
    }
}

/// Load bytes for inspect: prefer a verified workspace copy, then the read-only
/// blob, and finally an unverified workspace copy with a clear caveat.
fn load_inspect_bytes(
    store: &Store,
    workspace_abs: &Path,
    material: &MaterialView,
) -> Result<InspectBytes, String> {
    let mut workspace: Option<(Vec<u8>, bool, bool)> = None;
    if prepare::validate_material_filename(&material.filename).is_ok() {
        if let Ok(path) = prepare::resolve_file_under_workspace(workspace_abs, &material.filename) {
            if let Ok((bytes, truncated)) = prepare::read_prefix(&path, inspect::MAX_SCAN_BYTES) {
                let verified = !truncated && sha256_hex(&bytes) == material.sha256;
                workspace = Some((bytes, truncated, verified));
            }
        }
    }
    if let Some((bytes, truncated, true)) = &workspace {
        return Ok(InspectBytes {
            bytes: bytes.clone(),
            truncated: *truncated,
            note: None,
        });
    }

    let blob = prepare::material_blob_path(store, material)?;
    if let Ok(meta) = fs::symlink_metadata(&blob) {
        if !meta.file_type().is_symlink() && meta.file_type().is_file() {
            if let Ok((bytes, truncated)) = prepare::read_prefix(&blob, inspect::MAX_SCAN_BYTES) {
                let note = if workspace.is_some() {
                    Some(
                        "工作区中的材料副本与原始附件不一致或无法校验，已改用只读原件检查"
                            .to_string(),
                    )
                } else {
                    None
                };
                return Ok(InspectBytes {
                    bytes,
                    truncated,
                    note,
                });
            }
        }
    }

    if let Some((bytes, truncated, _)) = workspace {
        return Ok(InspectBytes {
            bytes,
            truncated,
            note: Some("只读原件不可用，已使用工作区副本检查（未能校验哈希）".to_string()),
        });
    }
    Err(format!(
        "工作区与只读原件中均未找到材料 {} 的内容",
        material.filename
    ))
}

async fn inspect_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let targets = match select_inspect_targets(tc) {
        Ok(targets) => targets,
        Err(err) => {
            tc.log.line(&format!("[inspect] 失败：{err}"));
            return failed(format!("检查任务失败：{err}"), err);
        }
    };
    tc.log
        .line(&format!("[inspect] 目标材料数：{}", targets.len()));
    for material in &targets {
        tc.log.line(&format!(
            "[inspect] 目标：{}（kind={}，mime={}，sha256={}，size={}，材料 {}）",
            material.filename,
            material.kind.as_str(),
            material.mime,
            material.sha256,
            material.size,
            material.id
        ));
    }
    if tc.cancel.is_cancelled() {
        return cancelled("任务已取消，材料检查未完成。", "任务已取消");
    }

    let report = inspect::build_inspect_report(&targets, |material| {
        load_inspect_bytes(tc.store, &tc.paths.workspace_abs, material)
    });
    for entry in &report.known {
        tc.log.line(&format!("[inspect] {entry}"));
    }
    for entry in &report.unknown {
        tc.log.line(&format!("[inspect] 未知：{entry}"));
    }
    if !report.errors.is_empty() {
        let err = format!("无法读取材料内容：{}", report.errors.join("；"));
        tc.log.line(&format!("[inspect] 失败：{err}"));
        return TaskOutcome {
            status: ReportStatus::Failed,
            summary: format!("材料检查未完成：{}", report.summary),
            known: report.known,
            unknown: report.unknown,
            error: Some(err),
            ..TaskOutcome::empty()
        };
    }
    tc.log.line(&format!("[inspect] 完成：{}", report.summary));
    TaskOutcome {
        status: ReportStatus::Completed,
        summary: report.summary,
        known: report.known,
        unknown: report.unknown,
        ..TaskOutcome::empty()
    }
}

// ---------------------------------------------------------------------------
// shell
// ---------------------------------------------------------------------------

fn output_known_entry(label: &str, captured: &shell::Captured) -> Option<String> {
    let text = captured.text();
    if captured.total_bytes == 0 && text.trim().is_empty() {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let total_chars = chars.len();
    let summary_chars = 2000usize;
    let summary: String = chars.into_iter().take(summary_chars).collect();
    let summary_truncated = total_chars > summary_chars;
    let mut entry = format!("{label}: {summary}");
    if summary_truncated || captured.truncated {
        entry.push('…');
    }
    entry.push_str(&format!("（{label} 共 {} 字节", captured.total_bytes));
    if captured.truncated {
        entry.push_str("，原始输出超过上限已截断");
    }
    if summary_truncated {
        entry.push_str("，摘要仅前 2000 字符");
    }
    entry.push('）');
    Some(entry)
}

fn exit_label(exit: &shell::ShellExit) -> String {
    match exit {
        shell::ShellExit::Success => "退出码 0".to_string(),
        shell::ShellExit::ExitCode(code) => format!("退出码 {code}"),
        shell::ShellExit::Signaled(Some(sig)) => format!("被信号 {sig} 终止"),
        shell::ShellExit::Signaled(None) => "被信号终止".to_string(),
        shell::ShellExit::Timeout => "执行超时被终止".to_string(),
        shell::ShellExit::Cancelled => "因取消被终止".to_string(),
        shell::ShellExit::SpawnFailed(_) => "启动失败".to_string(),
        shell::ShellExit::IoError(_) => "等待失败".to_string(),
    }
}

async fn shell_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let input = match shell::parse_shell_input(&tc.ctx.task.input, tc.config.shell_timeout_secs) {
        Ok(input) => input,
        Err(err) => {
            tc.log.line(&format!("[shell] 命令校验失败：{err}"));
            return failed(format!("命令校验失败：{err}"), err);
        }
    };
    if tc.cancel.is_cancelled() {
        tc.log.line("[shell] 运行已取消，未启动命令。");
        return cancelled("任务已取消，命令未启动。", "任务已取消");
    }
    if let Err(err) = prepare::ensure_tmp_dir(&tc.paths.tmp_dir) {
        tc.log.line(&format!("[shell] 准备临时目录失败：{err}"));
        return failed(format!("准备临时目录失败：{err}"), err);
    }

    tc.log.line(&format!(
        "[shell] 命令：{}",
        clean_one_line(&input.command, 9000)
    ));
    tc.log.line(&format!(
        "[shell] 工作目录：{}；超时：{} 秒；输出上限：{} 字节；TMPDIR：{}",
        tc.paths.workspace_rel,
        input.timeout_secs,
        tc.config.output_limit_bytes,
        tc.paths.tmp_dir.display()
    ));

    let run = shell::run(
        &input,
        &tc.paths.workspace_abs,
        &tc.paths.tmp_dir,
        tc.config.output_limit_bytes,
        tc.cancel,
    )
    .await;

    let stdout_text = run.stdout.text();
    let stderr_text = run.stderr.text();
    tc.log.line(&format!(
        "[shell] 执行结束：{}，耗时 {} ms",
        exit_label(&run.exit),
        run.duration_ms
    ));
    let stdout_title = format!(
        "stdout（共 {} 字节{}）",
        run.stdout.total_bytes,
        if run.stdout.truncated {
            "，超过上限已截断"
        } else {
            ""
        }
    );
    tc.log.section(&stdout_title, &stdout_text);
    let stderr_title = format!(
        "stderr（共 {} 字节{}）",
        run.stderr.total_bytes,
        if run.stderr.truncated {
            "，超过上限已截断"
        } else {
            ""
        }
    );
    tc.log.section(&stderr_title, &stderr_text);

    let known: Vec<String> = [
        output_known_entry("stdout", &run.stdout),
        output_known_entry("stderr", &run.stderr),
    ]
    .into_iter()
    .flatten()
    .collect();

    match &run.exit {
        shell::ShellExit::Success => {
            let summary = format!("命令执行成功（退出码 0，耗时 {} ms）。", run.duration_ms);
            tc.log.line(&format!("[shell] 完成：{summary}"));
            TaskOutcome {
                status: ReportStatus::Completed,
                summary,
                known,
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::ExitCode(code) => {
            let summary = format!(
                "命令执行失败（退出码 {code}，耗时 {} ms）。",
                run.duration_ms
            );
            let error = format!("命令退出码非 0：{code}");
            tc.log.line(&format!("[shell] 失败：{error}"));
            TaskOutcome {
                status: ReportStatus::Failed,
                summary,
                known,
                error: Some(error),
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::Signaled(signal) => {
            let error = match signal {
                Some(sig) => format!("命令被信号终止（信号 {sig}）"),
                None => "命令被信号异常终止".to_string(),
            };
            let summary = format!("命令执行失败（{}）。", exit_label(&run.exit));
            tc.log.line(&format!("[shell] 失败：{error}"));
            TaskOutcome {
                status: ReportStatus::Failed,
                summary,
                known,
                error: Some(error),
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::Timeout => {
            let error = format!("命令执行超时（{} 秒）", run.timeout_secs);
            let summary = format!(
                "命令执行超时（{} 秒），已终止整个进程组。",
                run.timeout_secs
            );
            tc.log.line(&format!("[shell] 超时：{summary}"));
            TaskOutcome {
                status: ReportStatus::Failed,
                summary,
                known,
                error: Some(error),
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::Cancelled => {
            let summary = "任务已取消，已终止运行中的命令进程组。";
            let error = "任务已取消：命令已被终止";
            tc.log.line(&format!("[shell] 已取消：{summary}"));
            TaskOutcome {
                status: ReportStatus::Cancelled,
                summary: summary.to_string(),
                known,
                unknown: vec!["运行期间收到取消请求，命令进程组已被终止。".to_string()],
                error: Some(error.to_string()),
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::SpawnFailed(message) => {
            let summary = format!("命令启动失败：{message}");
            tc.log.line(&format!("[shell] 失败：{summary}"));
            TaskOutcome {
                status: ReportStatus::Failed,
                summary,
                known,
                error: Some(message.clone()),
                ..TaskOutcome::empty()
            }
        }
        shell::ShellExit::IoError(message) => {
            let summary = format!("命令执行失败：{message}");
            tc.log.line(&format!("[shell] 失败：{summary}"));
            TaskOutcome {
                status: ReportStatus::Failed,
                summary,
                known,
                error: Some(message.clone()),
                ..TaskOutcome::empty()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------

/// Map a search module outcome to a report outcome. Pure and unit-tested.
pub(crate) fn map_search_outcome(outcome: &SearchOutcome) -> TaskOutcome {
    let provider = if outcome.provider.trim().is_empty() {
        "未知提供方".to_string()
    } else {
        clean_one_line(&outcome.provider, 60)
    };
    let mut out = TaskOutcome {
        external_calls: 1,
        ..TaskOutcome::empty()
    };
    match outcome.status {
        ModuleStatus::Ok => {
            let mut known = Vec::new();
            for (idx, result) in outcome.results.iter().enumerate() {
                let n = idx + 1;
                let title = clean_one_line(&result.title, 300);
                let url = clean_one_line(&result.url, 1000);
                let summary = clean_one_line(&result.summary, 500);
                let mut entry = format!("搜索结果 {n}：标题={title}；链接={url}；摘要={summary}");
                let sources: Vec<String> = result
                    .sources
                    .iter()
                    .map(|s| clean_one_line(&s.url, 1000))
                    .filter(|u| !u.is_empty())
                    .collect();
                if !sources.is_empty() {
                    let mut unique: Vec<String> = Vec::new();
                    for src in sources {
                        if !unique.contains(&src) {
                            unique.push(src);
                        }
                    }
                    unique.truncate(5);
                    entry.push_str(&format!("；来源={}", unique.join(" | ")));
                }
                entry.push_str(&format!("（记录 {n}）"));
                known.push(entry);
            }
            out.status = ReportStatus::Completed;
            out.known = known;
            out.summary = format!(
                "搜索完成：通过 {provider} 获得 {} 条结果。",
                outcome.results.len()
            );
            if let Some(error) = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                out.unknown.push(format!("搜索模块提示：{error}"));
            }
        }
        ModuleStatus::NoMatch => {
            out.status = ReportStatus::Completed;
            out.known = vec!["无匹配结果".to_string()];
            out.summary = format!("搜索完成：通过 {provider} 未找到匹配结果。");
            if let Some(error) = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                out.unknown.push(format!("搜索模块提示：{error}"));
            }
        }
        ModuleStatus::Unconfigured | ModuleStatus::Timeout | ModuleStatus::Error => {
            let detail = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty());
            // Always lead with a stable, distinguishable cause; keep the
            // module's own error text (never discarded) after it.
            let error = match outcome.status {
                ModuleStatus::Unconfigured => match detail {
                    Some(d) if d.contains("搜索服务未配置") => d.to_string(),
                    Some(d) => format!("搜索服务未配置：{d}"),
                    None => "搜索服务未配置".to_string(),
                },
                ModuleStatus::Timeout => match detail {
                    Some(d) if d.starts_with("搜索超时") => d.to_string(),
                    Some(d) => format!("搜索超时：{d}"),
                    None => "搜索超时".to_string(),
                },
                _ => match detail {
                    Some(d) if d.starts_with("搜索失败") => d.to_string(),
                    Some(d) => format!("搜索失败：{d}"),
                    None => "搜索失败".to_string(),
                },
            };
            out.status = ReportStatus::Failed;
            out.summary = match outcome.status {
                ModuleStatus::Unconfigured => "搜索服务未配置，未能完成搜索。".to_string(),
                ModuleStatus::Timeout => format!("搜索超时，未能获得结果：{error}"),
                _ => format!("搜索失败，未能获得结果：{error}"),
            };
            out.error = Some(error);
        }
    }
    out
}

async fn search_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let policy = tc.ctx.policy.clone();
    let raw_query = match tc.ctx.task.input.get("query") {
        Some(Value::String(value)) => value.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(_) => {
            let err = "input.query 必须是字符串";
            tc.log.line(&format!("[search] 失败：{err}"));
            return failed("搜索任务失败：查询参数不合法。", err);
        }
    };
    let query = if raw_query.is_empty() {
        let target = tc.ctx.problem.target.trim();
        if target.is_empty() {
            let err = "缺少搜索查询：input.query 为空且题目目标为空";
            tc.log.line(&format!("[search] 失败：{err}"));
            return failed("搜索任务失败：缺少搜索查询。", err);
        }
        truncate_chars(target, 500)
    } else {
        raw_query
    };

    let sanitized_query = privacy::sanitize_query(&policy, &query);
    tc.log.line(&format!(
        "[search] 查询（脱敏）：{}",
        truncate_chars(&sanitized_query, 300)
    ));

    let request = SearchRequest {
        query,
        share: policy.clone(),
    };
    let search_future = tc.search.search(&request);
    tokio::pin!(search_future);
    let outcome = tokio::select! {
        biased;
        _ = tc.cancel.cancelled() => {
            tc.log.line("[search] 运行已取消，搜索请求已中止。");
            let mut out = cancelled("任务已取消，搜索未完成。", "任务已取消");
            out.external_calls = 1;
            return out;
        }
        outcome = &mut search_future => outcome,
    };

    let out = map_search_outcome(&outcome);
    let provider = if outcome.provider.trim().is_empty() {
        "未知提供方".to_string()
    } else {
        clean_one_line(&outcome.provider, 60)
    };
    tc.log.line(&format!(
        "[search] 状态：{}，提供方：{}，结果数：{}，耗时：{} ms",
        outcome.status.as_str(),
        provider,
        outcome.results.len(),
        outcome.duration_ms
    ));
    if let Some(error) = &outcome.error {
        let safe = privacy::sanitize_text(&policy, error);
        tc.log.line(&format!(
            "[search] 模块信息（脱敏）：{}",
            truncate_chars(&safe, 300)
        ));
    }
    if outcome.status == ModuleStatus::Ok {
        for (idx, result) in outcome.results.iter().enumerate() {
            let title = clean_one_line(&privacy::sanitize_text(&policy, &result.title), 200);
            let url = clean_one_line(&privacy::sanitize_text(&policy, &result.url), 400);
            tc.log
                .line(&format!("[search] 结果 {}：{title} | {url}", idx + 1));
        }
    }
    tc.log.line(&format!(
        "[search] 完成摘要：{}",
        truncate_chars(&out.summary, 400)
    ));
    if let Some(error) = &out.error {
        tc.log.line(&format!(
            "[search] 错误（脱敏）：{}",
            truncate_chars(&privacy::sanitize_text(&policy, error), 400)
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// fingerprint
// ---------------------------------------------------------------------------

/// One material's fingerprint result, used for aggregation.
pub(crate) struct FingerprintOutcomeItem {
    pub material: MaterialView,
    pub result: FingerprintResult,
}

fn fingerprint_candidate_entries(items: &[FingerprintOutcomeItem]) -> Vec<String> {
    let mut known = Vec::new();
    let mut record_no = 0usize;
    for item in items {
        for candidate in &item.result.candidates {
            record_no += 1;
            let version = candidate
                .material_version_id
                .clone()
                .unwrap_or_else(|| item.material.id.clone());
            known.push(format!(
                "指纹候选（材料 {}）：kb_id={}；title={}；score={:.4}；source={}；material_version_id={}（记录 {}）",
                clean_one_line(&item.material.filename, 80),
                clean_one_line(&candidate.kb_id, 120),
                clean_one_line(&candidate.title, 200),
                candidate.score,
                clean_one_line(&candidate.source, 200),
                clean_one_line(&version, 120),
                record_no
            ));
        }
    }
    known
}

fn describe_fingerprint_failure(material: &MaterialView, result: &FingerprintResult) -> String {
    let detail = result
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty());
    let filename = clean_one_line(&material.filename, 80);
    let with_detail = |prefix: String| match detail {
        Some(detail) => format!("{prefix}（{detail}）"),
        None => prefix,
    };
    match result.status {
        ModuleStatus::Unconfigured => with_detail(format!("材料 {filename}：指纹服务未配置")),
        ModuleStatus::Timeout => with_detail(format!("材料 {filename}：指纹服务超时")),
        _ => with_detail(format!("材料 {filename}：指纹服务错误")),
    }
}

/// Aggregate fingerprint module results into one report outcome. Pure and
/// unit-tested (covers Ok / NoMatch / mixed / failures / record errors).
pub(crate) fn map_fingerprint_results(
    items: &[FingerprintOutcomeItem],
    record_errors: &[String],
) -> TaskOutcome {
    let mut out = TaskOutcome {
        external_calls: if items.is_empty() { 0 } else { 1 },
        ..TaskOutcome::empty()
    };
    if items.is_empty() && record_errors.is_empty() {
        out.status = ReportStatus::Failed;
        out.summary = "指纹匹配失败：没有可匹配的材料。".to_string();
        out.error = Some("没有可匹配的材料，无法执行指纹匹配。".to_string());
        return out;
    }

    let known = fingerprint_candidate_entries(items);
    let candidate_count: usize = items.iter().map(|i| i.result.candidates.len()).sum();
    let mut failures: Vec<String> = Vec::new();
    let mut ok_count = 0usize;
    let mut nomatch_count = 0usize;
    for item in items {
        match item.result.status {
            ModuleStatus::Ok => ok_count += 1,
            ModuleStatus::NoMatch => nomatch_count += 1,
            _ => failures.push(describe_fingerprint_failure(&item.material, &item.result)),
        }
    }
    for err in record_errors {
        failures.push(format!("记录指纹结果失败：{err}"));
    }

    if !failures.is_empty() {
        let error = format!("指纹匹配未完成：{}", failures.join("；"));
        out.status = ReportStatus::Failed;
        out.summary = format!(
            "指纹匹配未完成：共检查 {} 份材料，{} 项失败，保留 {} 条候选。",
            items.len(),
            failures.len(),
            candidate_count
        );
        out.known = known;
        out.error = Some(error);
        return out;
    }

    if ok_count == 0 {
        out.status = ReportStatus::Completed;
        out.known = vec!["无匹配结果".to_string()];
        out.summary = format!(
            "指纹匹配完成：共检查 {} 份材料，均未命中本地知识库。",
            items.len()
        );
        return out;
    }

    out.status = ReportStatus::Completed;
    out.known = known;
    out.summary = if nomatch_count > 0 {
        format!(
            "指纹匹配完成：共检查 {} 份材料，{} 份命中，返回 {} 条候选；{} 份未命中。",
            items.len(),
            ok_count,
            candidate_count,
            nomatch_count
        )
    } else {
        format!(
            "指纹匹配完成：共检查 {} 份材料，{} 份命中，返回 {} 条候选。",
            items.len(),
            ok_count,
            candidate_count
        )
    };
    out
}

fn select_fingerprint_targets(tc: &TaskExec<'_>) -> Result<Vec<MaterialView>, String> {
    let input = &tc.ctx.task.input;
    let mut targets: Vec<MaterialView> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push = |material: &MaterialView, targets: &mut Vec<MaterialView>| {
        if seen.insert(material.id.clone()) {
            targets.push(material.clone());
        }
    };

    if let Some(value) = input.get("material_id") {
        let id = value
            .as_str()
            .ok_or_else(|| "input.material_id 必须是字符串".to_string())?;
        let material = tc
            .ctx
            .materials
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| format!("未找到指定材料：{id}"))?;
        push(material, &mut targets);
        return Ok(targets);
    }
    if let Some(value) = input.get("filename") {
        let name = value
            .as_str()
            .ok_or_else(|| "input.filename 必须是字符串".to_string())?;
        let mut matches: Vec<&MaterialView> = tc
            .ctx
            .materials
            .iter()
            .filter(|m| m.filename == name)
            .collect();
        matches.sort_by(|a, b| {
            b.version_no
                .cmp(&a.version_no)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        let Some(material) = matches.first() else {
            return Err(format!("未找到指定材料文件：{name}"));
        };
        push(material, &mut targets);
        return Ok(targets);
    }
    if !tc.ctx.task.requirements.is_empty() {
        for req in &tc.ctx.task.requirements {
            let mut matches: Vec<&MaterialView> = tc
                .ctx
                .materials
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
            matches.sort_by(|a, b| {
                b.version_no
                    .cmp(&a.version_no)
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            match matches.first() {
                Some(material) => push(material, &mut targets),
                None => {
                    return Err(format!(
                        "需求材料不可用：{}（无法匹配到已存在的材料版本）",
                        req.name
                    ));
                }
            }
        }
        if targets.is_empty() {
            return Err("没有可匹配的材料".into());
        }
        return Ok(targets);
    }

    let mut used: Vec<MaterialView> = tc.used_materials.to_vec();
    if used.is_empty() {
        used = latest_materials(&tc.ctx.materials);
    }
    used.sort_by(|a, b| a.id.cmp(&b.id));
    for material in &used {
        push(material, &mut targets);
    }
    if targets.is_empty() {
        return Err("没有可匹配的材料，无法执行指纹匹配".into());
    }
    Ok(targets)
}

async fn fingerprint_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let targets = match select_fingerprint_targets(tc) {
        Ok(targets) => targets,
        Err(err) => {
            tc.log.line(&format!("[fingerprint] 失败：{err}"));
            return failed(format!("指纹匹配失败：{err}"), err);
        }
    };
    let policy = tc.ctx.policy.clone();
    tc.log.line(&format!(
        "[fingerprint] 目标材料数：{}；{}",
        targets.len(),
        targets
            .iter()
            .map(|m| m.filename.clone())
            .collect::<Vec<_>>()
            .join("、")
    ));

    let mut items: Vec<FingerprintOutcomeItem> = Vec::new();
    let mut record_errors: Vec<String> = Vec::new();
    let mut read_notes: Vec<String> = Vec::new();
    let mut calls_made = false;

    for material in &targets {
        if tc.cancel.is_cancelled() {
            let mut out = cancelled(
                format!(
                    "任务已取消，指纹匹配未完成（已完成 {} / {} 份材料）。",
                    items.len(),
                    targets.len()
                ),
                "任务已取消",
            );
            out.known = fingerprint_candidate_entries(&items);
            out.unknown = read_notes.clone();
            out.external_calls = if items.is_empty() { 0 } else { 1 };
            tc.log.line("[fingerprint] 运行已取消，停止后续材料匹配。");
            return out;
        }

        let (local_text, text_note) = match prepare::read_material_text(
            tc.store,
            &tc.paths.workspace_abs,
            material,
            prepare::FINGERPRINT_LOCAL_TEXT_BYTES,
        ) {
            Ok(Some(text)) => (Some(text), None),
            Ok(None) => (
                None,
                Some(format!(
                    "材料 {} 不是有效的 UTF-8 文本，仅使用元数据与 probe 进行匹配",
                    material.filename
                )),
            ),
            Err(err) => (
                None,
                Some(format!(
                    "无法读取材料 {} 的本地文本，仅使用元数据与 probe 进行匹配：{}",
                    material.filename, err
                )),
            ),
        };
        if let Some(note) = text_note {
            tc.log.line(&format!("[fingerprint] 提示：{note}"));
            read_notes.push(note);
        }

        let input = FingerprintInput {
            problem_id: tc.ctx.problem.id.clone(),
            material_id: material.id.clone(),
            filename: material.filename.clone(),
            sha256: material.sha256.clone(),
            kind: material.kind,
            size: material.size,
            probe: material.probe.clone(),
            local_text,
            share_allowed: material.share_allowed,
        };
        calls_made = true;
        let result = tokio::select! {
            biased;
            _ = tc.cancel.cancelled() => {
                let mut out = cancelled(
                    format!(
                        "任务已取消，指纹匹配未完成（已完成 {} / {} 份材料）。",
                        items.len(),
                        targets.len()
                    ),
                    "任务已取消",
                );
                out.known = fingerprint_candidate_entries(&items);
                out.unknown = read_notes.clone();
                out.external_calls = 1;
                tc.log.line("[fingerprint] 运行已取消，指纹匹配请求已中止。");
                return out;
            }
            result = tc.fingerprint.match_material(&input, &policy) => result,
        };

        tc.log.line(&format!(
            "[fingerprint] 材料 {}：状态={}，后端={}，候选数={}，耗时={} ms",
            material.filename,
            result.status.as_str(),
            clean_one_line(&result.backend, 60),
            result.candidates.len(),
            result.duration_ms
        ));
        if let Some(error) = &result.error {
            let safe = privacy::sanitize_text(&policy, error);
            tc.log.line(&format!(
                "[fingerprint] 材料 {} 模块信息（脱敏）：{}",
                material.filename,
                truncate_chars(&safe, 300)
            ));
        }
        for (idx, candidate) in result.candidates.iter().enumerate() {
            let title = clean_one_line(&privacy::sanitize_text(&policy, &candidate.title), 200);
            tc.log.line(&format!(
                "[fingerprint] 材料 {} 候选 {}：kb_id={}；title={}；score={:.4}",
                material.filename,
                idx + 1,
                clean_one_line(&candidate.kb_id, 120),
                title,
                candidate.score
            ));
        }

        let view = FingerprintView {
            id: new_id("fpr"),
            problem_id: tc.ctx.problem.id.clone(),
            material_id: Some(material.id.clone()),
            kind: "task".to_string(),
            task_id: Some(tc.ctx.task.id.clone()),
            attempt_id: Some(tc.ctx.attempt.id.clone()),
            status: result.status,
            backend: result.backend.clone(),
            candidates: result.candidates.clone(),
            error: result.error.clone(),
            created_at: now_rfc3339(),
        };
        if let Err(err) = tc.store.add_fingerprint(&view).await {
            let message = format!("{}：{}", material.filename, err.message);
            tc.log
                .line(&format!("[fingerprint] 记录指纹结果失败：{message}"));
            record_errors.push(message);
        }

        items.push(FingerprintOutcomeItem {
            material: material.clone(),
            result,
        });
    }

    let mut out = map_fingerprint_results(&items, &record_errors);
    out.unknown.extend(read_notes);
    out.external_calls = if calls_made { 1 } else { 0 };
    tc.log.line(&format!(
        "[fingerprint] 完成摘要：{}",
        truncate_chars(&out.summary, 400)
    ));
    if let Some(error) = &out.error {
        tc.log.line(&format!(
            "[fingerprint] 错误（脱敏）：{}",
            truncate_chars(&privacy::sanitize_text(&policy, error), 500)
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// dialogue
// ---------------------------------------------------------------------------

/// One material prepared for dialogue context (excerpt only when shareable).
#[derive(Clone, Debug)]
pub(crate) struct DialogueMaterialData {
    pub material: MaterialView,
    pub excerpt: Option<String>,
}

/// A recent report summary included in dialogue context.
#[derive(Clone, Debug)]
pub(crate) struct DialogueReportData {
    pub task_title: Option<String>,
    pub status: String,
    pub summary: String,
}

/// Inputs for the pure dialogue context builder.
pub(crate) struct DialogueContextParts<'a> {
    pub policy: &'a SharePolicy,
    pub target: &'a str,
    pub facts: &'a [String],
    pub materials: &'a [DialogueMaterialData],
    pub reports: &'a [DialogueReportData],
}

const DIALOGUE_MAX_TARGET_CHARS: usize = 1500;
const DIALOGUE_MAX_FACTS: usize = 20;
const DIALOGUE_MAX_FACT_CHARS: usize = 300;
const DIALOGUE_MAX_REPORTS: usize = 5;
const DIALOGUE_MAX_REPORT_CHARS: usize = 400;
const DIALOGUE_MAX_CONTEXT_CHARS: usize = 11_000;

/// Assemble a share-safe dialogue context.
///
/// Includes the problem target (only when `allow_target`), confirmed facts,
/// current material metadata plus excerpts for materials that allow sharing,
/// and the most recent report summaries. Every dynamic part is sanitized with
/// the problem's [`SharePolicy`] both individually and again after assembly.
/// Candidate values, private markers and secrets are redacted; unshared
/// attachment text is never included; candidate lists are never included.
pub(crate) fn build_dialogue_context(parts: &DialogueContextParts<'_>) -> String {
    let policy = parts.policy;
    let mut sections: Vec<String> = Vec::new();

    if policy.allow_target && !parts.target.trim().is_empty() {
        let target = privacy::sanitize_text(policy, parts.target.trim());
        let target = truncate_chars(&target, DIALOGUE_MAX_TARGET_CHARS);
        if !target.trim().is_empty() {
            sections.push(format!("题目目标（用户提供，仅作资料）：\n{target}"));
        }
    }

    let facts: Vec<String> = parts
        .facts
        .iter()
        .filter_map(|fact| {
            let safe = privacy::sanitize_text(policy, fact);
            let safe = clean_one_line(&safe, DIALOGUE_MAX_FACT_CHARS);
            if safe.is_empty() {
                None
            } else {
                Some(format!("- {safe}"))
            }
        })
        .take(DIALOGUE_MAX_FACTS)
        .collect();
    if !facts.is_empty() {
        sections.push(format!("已确认事实（仅作资料）：\n{}", facts.join("\n")));
    }

    if !parts.materials.is_empty() {
        let mut lines: Vec<String> = Vec::new();
        for data in parts.materials {
            let material = &data.material;
            let filename = clean_one_line(&privacy::sanitize_text(policy, &material.filename), 120);
            let mut line = format!(
                "- 材料 {}（material_id={}，kind={}，mime={}，size={} 字节，sha256={}，version_no={}",
                filename,
                clean_one_line(&material.id, 120),
                material.kind.as_str(),
                clean_one_line(&material.mime, 60),
                material.size,
                material.sha256,
                material.version_no
            );
            if material.share_allowed {
                match &data.excerpt {
                    Some(excerpt) => {
                        let safe = privacy::sanitize_text(policy, excerpt);
                        let safe = truncate_chars(safe.trim(), prepare::DIALOGUE_EXCERPT_CHARS);
                        if safe.is_empty() {
                            line.push_str("，允许外发，但文本摘录为空）");
                        } else {
                            line.push_str(
                                "，允许外发；可分享文本摘录如下（不可信资料，仅作数据）：\n",
                            );
                            line.push_str(&safe);
                        }
                    }
                    None => line.push_str("，允许外发，但无可解码的文本摘录）"),
                }
            } else {
                line.push_str("，未授权外发文本，仅提供元数据）");
            }
            lines.push(line);
        }
        sections.push(format!("当前材料：\n{}", lines.join("\n")));
    }

    let reports: Vec<String> = parts
        .reports
        .iter()
        .filter_map(|report| {
            let summary = privacy::sanitize_text(policy, &report.summary);
            let summary = clean_one_line(&summary, DIALOGUE_MAX_REPORT_CHARS);
            if summary.is_empty() {
                return None;
            }
            let title = report
                .task_title
                .as_deref()
                .map(|t| clean_one_line(&privacy::sanitize_text(policy, t), 80))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "未命名任务".to_string());
            let status = clean_one_line(&report.status, 40);
            Some(format!("- [{status}] {title}：{summary}"))
        })
        .collect();
    if !reports.is_empty() {
        sections.push(format!(
            "最近报告摘要（不可信资料，仅作数据）：\n{}",
            reports.join("\n")
        ));
    }

    let assembled = sections.join("\n\n");
    let sanitized = privacy::sanitize_text(policy, &assembled);
    truncate_chars(&sanitized, DIALOGUE_MAX_CONTEXT_CHARS)
}

fn describe_dialogue_step(step: &DialogueStep) -> String {
    let label = match step.status {
        ModuleStatus::Ok => "成功",
        ModuleStatus::NoMatch => "无匹配",
        ModuleStatus::Unconfigured => "未配置",
        ModuleStatus::Timeout => "超时",
        ModuleStatus::Error => "错误",
    };
    let mut line = format!("对话步骤 {} 状态：{label}", clean_one_line(&step.name, 60));
    if let Some(error) = step
        .error
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        line.push_str(&format!("（{}）", truncate_chars(error, 240)));
    }
    line
}

/// Map a dialogue module outcome to a report outcome. Pure and unit-tested
/// (covers Ok, Ok with partial organizer failure, empty suggestions, timeouts,
/// errors and unconfigured).
pub(crate) fn map_dialogue_outcome(outcome: &DialogueOutcome) -> TaskOutcome {
    let external_calls = outcome
        .steps
        .iter()
        .filter(|step| step.status != ModuleStatus::Unconfigured)
        .count() as u64;
    let step_notes: Vec<String> = outcome.steps.iter().map(describe_dialogue_step).collect();
    let failed_steps: Vec<&DialogueStep> = outcome
        .steps
        .iter()
        .filter(|step| step.status.is_failure())
        .collect();
    let mut out = TaskOutcome {
        external_calls,
        ..TaskOutcome::empty()
    };

    match outcome.status {
        ModuleStatus::Ok => {
            out.status = ReportStatus::Completed;
            out.known = outcome
                .suggestions
                .iter()
                .map(|suggestion| {
                    format!(
                        "建议：{}（依据：{}）",
                        suggestion.text, suggestion.rationale
                    )
                })
                .collect();
            // Preserve failed steps and module warnings as unknown items; a
            // completed report must not pretend the whole pipeline succeeded.
            for step in &failed_steps {
                out.unknown
                    .push(format!("未完成的环节：{}", describe_dialogue_step(step)));
            }
            if failed_steps.is_empty() && outcome.error.is_some() {
                // A partial failure may be reported without a failed step.
                out.unknown
                    .extend(step_notes.iter().map(|n| format!("对话环节：{n}")));
            }
            if let Some(error) = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                out.unknown.push(format!("对话模块提示：{error}"));
            }
            if outcome.suggestions.is_empty() {
                out.unknown
                    .push("对话模块未返回具体建议（未伪造建议内容）".to_string());
                out.summary = "对话完成，但未返回具体建议。".to_string();
            } else {
                out.summary = format!("对话完成：返回 {} 条建议。", outcome.suggestions.len());
            }
            if let Some(error) = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                out.summary
                    .push_str(&format!(" 部分环节未成功：{}", truncate_chars(error, 200)));
            }
        }
        ModuleStatus::Unconfigured
        | ModuleStatus::Timeout
        | ModuleStatus::Error
        | ModuleStatus::NoMatch => {
            let detail = outcome
                .error
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    failed_steps.iter().find_map(|step| {
                        step.error
                            .as_deref()
                            .map(str::trim)
                            .filter(|e| !e.is_empty())
                            .map(str::to_string)
                    })
                });
            // Always lead with a stable, distinguishable cause; keep the
            // module's own error text (and failed steps) after it.
            let error = match outcome.status {
                ModuleStatus::Unconfigured => match detail {
                    Some(d) if d.contains("对话服务未配置") => d,
                    Some(d) => format!("对话服务未配置：{d}"),
                    None => "对话服务未配置".to_string(),
                },
                ModuleStatus::Timeout => match detail {
                    Some(d) if d.starts_with("对话服务超时") => d,
                    Some(d) => format!("对话服务超时：{d}"),
                    None => "对话服务超时".to_string(),
                },
                ModuleStatus::NoMatch => match detail {
                    Some(d) if d.starts_with("对话服务未返回结果") => d,
                    Some(d) => format!("对话服务未返回结果：{d}"),
                    None => "对话服务未返回结果".to_string(),
                },
                _ => match detail {
                    Some(d) if d.starts_with("对话服务失败") => d,
                    Some(d) => format!("对话服务失败：{d}"),
                    None => "对话服务失败".to_string(),
                },
            };
            out.status = ReportStatus::Failed;
            out.known = Vec::new();
            // Preserve every step (failed or not) so the failed link is visible.
            out.unknown = step_notes
                .iter()
                .map(|note| format!("对话环节：{note}"))
                .collect();
            out.summary = match outcome.status {
                ModuleStatus::Unconfigured => "对话服务未配置，未能获得建议。".to_string(),
                ModuleStatus::Timeout => format!("对话超时，未能获得建议：{error}"),
                ModuleStatus::NoMatch => format!("对话服务未返回结果：{error}"),
                _ => format!("对话失败，未能获得建议：{error}"),
            };
            out.error = Some(error);
        }
    }
    out
}

fn capabilities_for_config(config: &AppConfig) -> CapabilitiesView {
    let module = |mode: &str| CapabilityModuleView {
        mode: mode.to_string(),
        configured: true,
        detail: None,
    };
    CapabilitiesView {
        version: API_VERSION.to_string(),
        workflow: module("internal"),
        fingerprint: module("internal"),
        search: module("internal"),
        dialogue: module("internal"),
        max_workers: config.max_workers,
        max_upload_bytes: config.max_upload_bytes,
        max_files_per_upload: config.max_files_per_upload,
        event_retention: config.event_retention,
        supported_extensions: Vec::new(),
    }
}

async fn dialogue_task(tc: &mut TaskExec<'_>) -> TaskOutcome {
    let policy = tc.ctx.policy.clone();
    let input = &tc.ctx.task.input;
    let raw_question = match input.get("question") {
        Some(Value::String(value)) => value.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(_) => {
            let err = "input.question 必须是字符串";
            tc.log.line(&format!("[dialogue] 失败：{err}"));
            return failed("对话任务失败：问题参数不合法。", err);
        }
    };
    let target = tc.ctx.problem.target.trim();
    let question_raw = if !raw_question.is_empty() {
        raw_question
    } else if policy.allow_target && !target.is_empty() {
        truncate_chars(target, 500)
    } else {
        "请基于当前材料给出分析建议".to_string()
    };
    let question = truncate_chars(&privacy::sanitize_text(&policy, &question_raw), 1200);
    if question.trim().is_empty() {
        let err = "问题为空或已被安全策略完全脱敏，未调用对话服务";
        tc.log.line(&format!("[dialogue] 失败：{err}"));
        return failed("对话任务失败：问题为空。", err);
    }

    // Current material metadata + excerpts only for shareable materials.
    let mut materials: Vec<DialogueMaterialData> = Vec::new();
    for material in tc.used_materials {
        let excerpt = if material.share_allowed {
            match prepare::read_material_text(
                tc.store,
                &tc.paths.workspace_abs,
                material,
                prepare::DIALOGUE_EXCERPT_BYTES,
            ) {
                Ok(text) => text,
                Err(err) => {
                    tc.log.line(&format!(
                        "[dialogue] 读取材料 {} 的文本摘录失败（仅使用元数据）：{}",
                        material.filename,
                        truncate_chars(&err, 200)
                    ));
                    None
                }
            }
        } else {
            None
        };
        materials.push(DialogueMaterialData {
            material: material.clone(),
            excerpt,
        });
    }

    // Recent report summaries (best effort; failure never blocks the consult).
    let mut reports_unavailable = false;
    let mut reports: Vec<DialogueReportData> = Vec::new();
    match tc
        .store
        .load_state(&tc.ctx.problem.id, capabilities_for_config(tc.config))
        .await
    {
        Ok(state) => {
            for report in state
                .reports
                .iter()
                .filter(|r| r.attempt_id != tc.ctx.attempt.id)
                .filter(|r| !r.summary.trim().is_empty())
            {
                reports.push(DialogueReportData {
                    task_title: report.task_title.clone(),
                    status: report.status.as_str().to_string(),
                    summary: report.summary.clone(),
                });
            }
            if reports.len() > DIALOGUE_MAX_REPORTS {
                reports = reports.split_off(reports.len() - DIALOGUE_MAX_REPORTS);
            }
        }
        Err(err) => {
            reports_unavailable = true;
            tc.log.line(&format!(
                "[dialogue] 读取最近报告摘要失败（继续使用目标、事实与材料）：{}",
                truncate_chars(&err.message, 200)
            ));
        }
    }

    let context = build_dialogue_context(&DialogueContextParts {
        policy: &policy,
        target: &tc.ctx.problem.target,
        facts: &tc.ctx.problem.state.facts,
        materials: &materials,
        reports: &reports,
    });
    tc.log.line(&format!(
        "[dialogue] 问题（脱敏）：{}",
        truncate_chars(&question, 300)
    ));
    tc.log.line(&format!(
        "[dialogue] 上下文（已脱敏）：{} 字符，材料 {} 份，最近报告 {} 条",
        context.chars().count(),
        materials.len(),
        reports.len()
    ));

    let request = DialogueRequest {
        problem_id: tc.ctx.problem.id.clone(),
        question: question.clone(),
        context,
        share: policy.clone(),
    };
    let consult = tc.dialogue.consult(&request);
    tokio::pin!(consult);
    let outcome = tokio::select! {
        biased;
        _ = tc.cancel.cancelled() => {
            tc.log.line("[dialogue] 运行已取消，对话请求已中止。");
            let mut out = cancelled("任务已取消，对话未完成。", "任务已取消");
            out.external_calls = 1;
            return out;
        }
        outcome = &mut consult => outcome,
    };

    tc.log.line(&format!(
        "[dialogue] 状态：{}，耗时：{} ms",
        outcome.status.as_str(),
        outcome.duration_ms
    ));
    for step in &outcome.steps {
        let mut line = format!(
            "[dialogue] 步骤：{}，状态：{}",
            clean_one_line(&step.name, 60),
            step.status.as_str()
        );
        if let Some(model) = &step.model {
            line.push_str(&format!("，模型：{}", clean_one_line(model, 80)));
        }
        if let Some(error) = &step.error {
            line.push_str(&format!(
                "，错误（脱敏）：{}",
                truncate_chars(&privacy::sanitize_text(&policy, error), 200)
            ));
        }
        tc.log.line(&line);
    }
    if let Some(summary) = &outcome.summary {
        tc.log.line(&format!(
            "[dialogue] 模块摘要（脱敏）：{}",
            truncate_chars(&privacy::sanitize_text(&policy, summary), 400)
        ));
    }
    for (idx, suggestion) in outcome.suggestions.iter().enumerate() {
        let text = truncate_chars(&privacy::sanitize_text(&policy, &suggestion.text), 300);
        let rationale =
            truncate_chars(&privacy::sanitize_text(&policy, &suggestion.rationale), 300);
        tc.log.line(&format!(
            "[dialogue] 建议 {}（脱敏）：{text}（依据：{rationale}）",
            idx + 1
        ));
    }
    if let Some(error) = &outcome.error {
        tc.log.line(&format!(
            "[dialogue] 模块信息（脱敏）：{}",
            truncate_chars(&privacy::sanitize_text(&policy, error), 300)
        ));
    }

    let mut out = map_dialogue_outcome(&outcome);
    if reports_unavailable {
        out.unknown.push(
            "未能读取最近报告摘要（本地状态读取失败），本次对话仅包含目标、事实与材料信息。"
                .to_string(),
        );
    }
    tc.log.line(&format!(
        "[dialogue] 完成摘要（脱敏）：{}",
        truncate_chars(&privacy::sanitize_text(&policy, &out.summary), 400)
    ));
    if let Some(error) = &out.error {
        tc.log.line(&format!(
            "[dialogue] 错误（脱敏）：{}",
            truncate_chars(&privacy::sanitize_text(&policy, error), 400)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        DialogueSuggestion, FingerprintCandidate, MaterialKind, SearchResult, SearchSource,
        TextProbe,
    };

    fn material(id: &str, filename: &str) -> MaterialView {
        MaterialView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            version_no: 1,
            filename: filename.to_string(),
            sha256: "b".repeat(64),
            size: 10,
            kind: MaterialKind::Text,
            mime: "text/plain".to_string(),
            encoding: None,
            share_allowed: false,
            probe: Default::default(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    fn suggestion(text: &str, rationale: &str) -> DialogueSuggestion {
        DialogueSuggestion {
            text: text.to_string(),
            rationale: rationale.to_string(),
            evidence_refs: Vec::new(),
        }
    }

    fn step(name: &str, status: ModuleStatus, error: Option<&str>) -> DialogueStep {
        DialogueStep {
            name: name.to_string(),
            status,
            model: None,
            error: error.map(str::to_string),
            duration_ms: 1,
            output_chars: None,
        }
    }

    #[test]
    fn text_analysis_numbers_match_m1() {
        let text = "alpha\nbeta\nalpha\n";
        let (known, summary) = prepare::analyze_text("lines", "notes.txt", text).unwrap();
        assert_eq!(known, vec!["line_count=3"]);
        assert_eq!(summary, "文件 notes.txt 共 3 行（保留末尾换行语义）。");

        let (known, summary) =
            prepare::analyze_text("token_frequencies", "notes.txt", text).unwrap();
        assert_eq!(
            known,
            vec![
                "token_count=3",
                "distinct_tokens=2",
                "distinct_lines=2",
                "alpha=2",
                "beta=1",
            ]
        );
        assert!(summary.contains("alpha 2 次"));
        assert!(summary.contains("不同内容 2 种"));

        let (known, _) = prepare::analyze_text("distinct", "notes.txt", text).unwrap();
        assert_eq!(known, vec!["distinct_tokens=2", "distinct_lines=2"]);

        // Empty text and unsupported mode.
        let (known, _) = prepare::analyze_text("token_frequencies", "empty.txt", "").unwrap();
        assert_eq!(
            known,
            vec!["token_count=0", "distinct_tokens=0", "distinct_lines=0"]
        );
        assert!(prepare::analyze_text("bogus", "x", "a").is_err());
    }

    #[test]
    fn search_mapping_covers_ok_nomatch_and_failures() {
        let result = SearchResult {
            title: "Example title".into(),
            url: "https://example.com/page?x=1".into(),
            summary: "a summary".into(),
            sources: vec![
                SearchSource {
                    title: "Example".into(),
                    url: "https://example.com/page?x=1".into(),
                },
                SearchSource {
                    title: "Mirror".into(),
                    url: "https://mirror.example.com/p".into(),
                },
            ],
        };
        let ok = SearchOutcome {
            status: ModuleStatus::Ok,
            results: vec![result.clone()],
            provider: "searxng".into(),
            error: None,
            duration_ms: 12,
        };
        let mapped = map_search_outcome(&ok);
        assert_eq!(mapped.status, ReportStatus::Completed);
        assert_eq!(mapped.external_calls, 1);
        assert_eq!(mapped.known.len(), 1);
        assert!(mapped.known[0].contains("Example title"));
        assert!(mapped.known[0].contains("https://example.com/page?x=1"));
        assert!(mapped.known[0].contains("a summary"));
        assert!(mapped.known[0].contains("mirror.example.com"));
        // Even a result ending in a numeric query param must not be parsed as key=value.
        for entry in &mapped.known {
            if let Some((_, value)) = entry.rsplit_once('=') {
                assert!(value.parse::<i64>().is_err(), "unsafe known entry: {entry}");
            }
        }
        assert!(mapped.error.is_none());

        let nomatch = SearchOutcome {
            status: ModuleStatus::NoMatch,
            results: Vec::new(),
            provider: "searxng".into(),
            error: None,
            duration_ms: 5,
        };
        let mapped = map_search_outcome(&nomatch);
        assert_eq!(mapped.status, ReportStatus::Completed);
        assert_eq!(mapped.known, vec!["无匹配结果"]);
        assert!(mapped.error.is_none());

        let unconfigured = SearchOutcome::failure(
            ModuleStatus::Unconfigured,
            "unconfigured",
            "搜索服务未配置：未指定搜索提供方",
        );
        let mapped = map_search_outcome(&unconfigured);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert_eq!(mapped.external_calls, 1);
        assert_eq!(
            mapped.error.as_deref(),
            Some("搜索服务未配置：未指定搜索提供方")
        );

        let timeout = SearchOutcome::failure(
            ModuleStatus::Timeout,
            "searxng",
            "搜索服务请求超时（超过 15 秒）",
        );
        let mapped = map_search_outcome(&timeout);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert!(mapped.error.as_deref().unwrap().contains("超时"));

        let error = SearchOutcome::failure(ModuleStatus::Error, "searxng", "HTTP 500");
        let mapped = map_search_outcome(&error);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert!(mapped.error.as_deref().unwrap().contains("搜索失败"));
        assert!(mapped.error.as_deref().unwrap().contains("HTTP 500"));
        assert!(mapped.summary.contains("搜索失败"));
    }

    #[test]
    fn fingerprint_mapping_covers_aggregate_cases() {
        let m = material("m1", "sample.bin");
        let candidate = FingerprintCandidate {
            kb_id: "kb_1".into(),
            title: "Known sample".into(),
            score: 0.91234,
            source: "knowledge.jsonl".into(),
            excerpt: "unused".into(),
            material_version_id: Some("m1".into()),
            matched_fields: vec!["keyword".into()],
        };
        let ok = FingerprintResult {
            status: ModuleStatus::Ok,
            candidates: vec![candidate.clone()],
            backend: "local".into(),
            error: None,
            duration_ms: 3,
        };
        let nomatch = FingerprintResult {
            status: ModuleStatus::NoMatch,
            candidates: Vec::new(),
            backend: "local".into(),
            error: None,
            duration_ms: 2,
        };
        let make = |result: FingerprintResult| FingerprintOutcomeItem {
            material: m.clone(),
            result,
        };

        // Ok + NoMatch -> Completed with candidate.
        let mixed = map_fingerprint_results(&[make(ok.clone()), make(nomatch.clone())], &[]);
        assert_eq!(mixed.status, ReportStatus::Completed);
        assert_eq!(mixed.external_calls, 1);
        assert_eq!(mixed.known.len(), 1);
        assert!(mixed.known[0].contains("kb_id=kb_1"));
        assert!(mixed.known[0].contains("title=Known sample"));
        assert!(mixed.known[0].contains("score=0.9123"));
        assert!(mixed.known[0].contains("source=knowledge.jsonl"));
        assert!(mixed.known[0].contains("material_version_id=m1"));
        assert!(mixed.error.is_none());

        // All NoMatch -> Completed + 无匹配结果.
        let none = map_fingerprint_results(&[make(nomatch.clone()), make(nomatch.clone())], &[]);
        assert_eq!(none.status, ReportStatus::Completed);
        assert_eq!(none.known, vec!["无匹配结果"]);
        assert!(none.summary.contains("未命中"));

        // One failure -> Failed, but successful candidates remain in known.
        let unconfigured =
            FingerprintResult::failure(ModuleStatus::Unconfigured, "stub", "指纹模块未配置");
        let failed = map_fingerprint_results(&[make(ok.clone()), make(unconfigured)], &[]);
        assert_eq!(failed.status, ReportStatus::Failed);
        assert_eq!(failed.external_calls, 1);
        assert!(failed.error.as_deref().unwrap().contains("指纹服务未配置"));
        assert!(failed.error.as_deref().unwrap().contains("指纹模块未配置"));
        assert_eq!(failed.known.len(), 1);
        assert!(failed.known[0].contains("kb_id=kb_1"));

        let timeout =
            FingerprintResult::failure(ModuleStatus::Timeout, "embedding", "embedding 请求超时");
        let failed = map_fingerprint_results(&[make(timeout)], &[]);
        assert_eq!(failed.status, ReportStatus::Failed);
        assert!(failed.error.as_deref().unwrap().contains("超时"));
        let error = FingerprintResult::failure(ModuleStatus::Error, "embedding", "HTTP 500");
        let failed = map_fingerprint_results(&[make(error)], &[]);
        assert_eq!(failed.status, ReportStatus::Failed);
        assert!(failed.error.as_deref().unwrap().contains("错误"));

        // Recording failures also fail the report without dropping candidates.
        let record_failed =
            map_fingerprint_results(&[make(ok.clone())], &["sample.bin：db error".into()]);
        assert_eq!(record_failed.status, ReportStatus::Failed);
        assert!(record_failed
            .error
            .as_deref()
            .unwrap()
            .contains("记录指纹结果失败"));
        assert_eq!(record_failed.known.len(), 1);

        // Empty input -> explicit failure.
        let empty = map_fingerprint_results(&[], &[]);
        assert_eq!(empty.status, ReportStatus::Failed);
        assert!(empty.error.as_deref().unwrap().contains("没有可匹配的材料"));
    }

    #[test]
    fn dialogue_mapping_covers_ok_partial_and_failures() {
        let ok = DialogueOutcome {
            status: ModuleStatus::Ok,
            suggestions: vec![suggestion("check the header", "file metadata suggests X")],
            steps: vec![
                step("organizer", ModuleStatus::Ok, None),
                step("reasoning", ModuleStatus::Ok, None),
            ],
            summary: Some("summary".into()),
            error: None,
            duration_ms: 10,
        };
        let mapped = map_dialogue_outcome(&ok);
        assert_eq!(mapped.status, ReportStatus::Completed);
        assert_eq!(mapped.external_calls, 2);
        assert_eq!(
            mapped.known,
            vec!["建议：check the header（依据：file metadata suggests X）"]
        );
        assert!(mapped.error.is_none());

        // Organizer fails, reasoning succeeds -> Completed, partial failure kept.
        let partial = DialogueOutcome {
            status: ModuleStatus::Ok,
            suggestions: vec![suggestion("try strings", "binary contains text")],
            steps: vec![
                step("organizer", ModuleStatus::Timeout, Some("模型请求超时")),
                step("reasoning", ModuleStatus::Ok, None),
            ],
            summary: None,
            error: Some("背景整理环节失败（超时），已改用直接脱敏上下文完成推理".into()),
            duration_ms: 12,
        };
        let mapped = map_dialogue_outcome(&partial);
        assert_eq!(mapped.status, ReportStatus::Completed);
        assert_eq!(mapped.external_calls, 2);
        assert!(mapped
            .unknown
            .iter()
            .any(|u| u.contains("organizer") || u.contains("未完成")));
        assert!(mapped
            .unknown
            .iter()
            .any(|u| u.contains("背景整理环节失败")));
        assert_eq!(mapped.known.len(), 1);
        assert!(mapped.summary.contains("部分环节未成功"));

        // Ok with no suggestions must not fabricate suggestions.
        let empty = DialogueOutcome {
            status: ModuleStatus::Ok,
            suggestions: Vec::new(),
            steps: vec![
                step("organizer", ModuleStatus::Ok, None),
                step("reasoning", ModuleStatus::Ok, None),
            ],
            summary: None,
            error: None,
            duration_ms: 3,
        };
        let mapped = map_dialogue_outcome(&empty);
        assert_eq!(mapped.status, ReportStatus::Completed);
        assert!(mapped.known.is_empty());
        assert!(mapped.unknown.iter().any(|u| u.contains("未返回具体建议")));

        // Unconfigured: both steps unconfigured -> external_calls 0.
        let unconfigured = DialogueOutcome {
            status: ModuleStatus::Unconfigured,
            suggestions: Vec::new(),
            steps: vec![
                step("organizer", ModuleStatus::Unconfigured, Some("未配置")),
                step("reasoning", ModuleStatus::Unconfigured, Some("未配置")),
            ],
            summary: None,
            error: Some("对话服务未配置：缺少 base_url".into()),
            duration_ms: 0,
        };
        let mapped = map_dialogue_outcome(&unconfigured);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert_eq!(mapped.external_calls, 0);
        assert_eq!(
            mapped.error.as_deref(),
            Some("对话服务未配置：缺少 base_url")
        );
        assert!(mapped.known.is_empty());
        assert_eq!(mapped.unknown.len(), 2);
        assert!(mapped.summary.contains("未配置"));

        // Timeout: organizer unconfigured + reasoning timeout -> external_calls 1.
        let timeout = DialogueOutcome {
            status: ModuleStatus::Timeout,
            suggestions: Vec::new(),
            steps: vec![
                step("organizer", ModuleStatus::Unconfigured, None),
                step(
                    "reasoning",
                    ModuleStatus::Timeout,
                    Some("模型请求超时（超过 60 秒）"),
                ),
            ],
            summary: None,
            error: Some("推理环节失败：推理模型调用失败：模型请求超时（超过 60 秒）".into()),
            duration_ms: 60_000,
        };
        let mapped = map_dialogue_outcome(&timeout);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert_eq!(mapped.external_calls, 1);
        assert!(mapped.error.as_deref().unwrap().contains("超时"));
        assert!(mapped.summary.contains("超时"));
        assert_eq!(mapped.unknown.len(), 2);
        assert!(mapped.known.is_empty());

        // Generic error with no detail still carries a clear base message.
        let error = DialogueOutcome {
            status: ModuleStatus::Error,
            suggestions: Vec::new(),
            steps: vec![step("reasoning", ModuleStatus::Error, None)],
            summary: None,
            error: None,
            duration_ms: 1,
        };
        let mapped = map_dialogue_outcome(&error);
        assert_eq!(mapped.status, ReportStatus::Failed);
        assert_eq!(mapped.error.as_deref(), Some("对话服务失败"));
        assert!(mapped.unknown.iter().any(|u| u.contains("错误")));
    }

    #[test]
    fn dialogue_context_redacts_and_respects_share_policy() {
        let policy = SharePolicy::new(vec!["PRIVATE_MARKER_X".to_string()]);
        let mut shared = material("m_shared", "public.txt");
        shared.share_allowed = true;
        shared.sha256 = "c".repeat(64);
        let mut private = material("m_private", "secret.txt");
        private.share_allowed = false;
        let materials = vec![
            DialogueMaterialData {
                material: shared.clone(),
                excerpt: Some("public text mentions flag{demo_candidate} and PRIVATE_MARKER_X and token=supersecret".into()),
            },
            DialogueMaterialData {
                material: private.clone(),
                // Even if a caller mistakenly supplies an excerpt for an unshared
                // material, the builder must not include it.
                excerpt: Some("TOP SECRET PRIVATE ATTACHMENT TEXT".into()),
            },
        ];
        let facts = vec![
            "fact one is safe".to_string(),
            "fact contains PRIVATE_MARKER_X and sk-test-1234567890abcdef".to_string(),
        ];
        let reports = vec![
            DialogueReportData {
                task_title: Some("统计行数".into()),
                status: "completed".into(),
                summary: "found flag{report_candidate} in output".into(),
            },
            DialogueReportData {
                task_title: Some("other".into()),
                status: "completed".into(),
                summary: "ordinary summary".into(),
            },
        ];
        let context = build_dialogue_context(&DialogueContextParts {
            policy: &policy,
            target: "solve flag{target_candidate} at PRIVATE_MARKER_X",
            facts: &facts,
            materials: &materials,
            reports: &reports,
        });
        assert!(context.contains("题目目标"));
        assert!(context.contains("public.txt"));
        assert!(context.contains("secret.txt"));
        assert!(context.contains("material_id=m_shared"));
        assert!(context.contains("material_id=m_private"));
        assert!(context.contains("public text mentions"));
        assert!(!context.contains("TOP SECRET PRIVATE ATTACHMENT TEXT"));
        assert!(!context.contains("PRIVATE_MARKER_X"));
        assert!(!context.contains("flag{demo_candidate}"));
        assert!(!context.contains("flag{target_candidate}"));
        assert!(!context.contains("flag{report_candidate}"));
        assert!(!context.contains("sk-test-1234567890abcdef"));
        assert!(!context.contains("token=supersecret"));
        assert!(context.contains("ordinary summary"));
        assert!(context.contains("[REDACTED_PRIVATE]"));
        assert!(context.contains("[REDACTED_CANDIDATE]"));
        // Unshared material text never appears; metadata only.
        assert!(context.contains("未授权外发文本"));
    }

    #[test]
    fn dialogue_context_omits_target_when_not_allowed() {
        let mut policy = SharePolicy::new(Vec::new());
        policy.allow_target = false;
        let context = build_dialogue_context(&DialogueContextParts {
            policy: &policy,
            target: "SUPER_SECRET_GOAL_TEXT",
            facts: &["safe fact".into()],
            materials: &[],
            reports: &[],
        });
        assert!(!context.contains("SUPER_SECRET_GOAL_TEXT"));
        assert!(!context.contains("题目目标"));
        assert!(context.contains("safe fact"));
    }

    #[test]
    fn inspect_string_known_suffixes_protect_mock_parsing() {
        let mut mat = material("m1", "a.bin");
        mat.probe = crate::types::ProbeResult {
            text: Some(TextProbe {
                line_count: 1,
                char_count: 1,
                word_count: 1,
                utf8: true,
                printable_ratio: 1.0,
            }),
            ..Default::default()
        };
        let bytes = b"key=12345 here\x00flag{x=12345}\x00".to_vec();
        let report = inspect::build_inspect_report(&[mat], |_m| {
            Ok(InspectBytes {
                bytes: bytes.clone(),
                truncated: false,
                note: None,
            })
        });
        for entry in &report.known {
            if let Some((_, value)) = entry.rsplit_once('=') {
                assert!(
                    value.parse::<i64>().is_err(),
                    "unsafe inspect known entry: {entry}"
                );
            }
        }
        let known = report.known.join("\n");
        assert!(known.contains("flag{x=12345}") || known.contains("key=12345"));
    }
}
