//! Deterministic offline planner used for the M1 demo and tests.
//!
//! The mock planner never talks to a network. It turns the structured context
//! produced by the engine into deterministic `PlanOutput` values:
//!
//! * first round with a text material: exactly two concurrent `text_analysis`
//!   tasks (line count and token frequencies);
//! * later rounds: aggregate the numeric `key=value` items in completed
//!   reports into confirmed facts and a summary conclusion, report failures and
//!   missing materials without auto-retrying, and answer user follow-ups from
//!   the same report values without creating new tasks.
//!
//! It is only ever selected when the configured mode is `mock`.

use super::{Planner, PlannerError};
use crate::types::{
    DecisionContext, DecisionMaterial, MaterialKind, MaterialRequirement, MessageView, ModelUsage,
    PlanOutput, PlanResult, PlannerMode, ReportStatus, ReportView, TaskKind, TaskSpec, WaitingHint,
};
use crate::util;
use async_trait::async_trait;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const MOCK_PROVIDER: &str = "mock";
const MOCK_MODEL: &str = "baton-mock";

/// Upper bound on inspect tasks generated for non-text materials.
const MAX_INSPECT_TASKS: usize = 5;

/// Conclusion shown when the problem has only a textual goal and no materials.
const NO_MATERIAL_CONCLUSION: &str =
    "目前只有文字目标，没有可分析的附件。请补充材料，或直接说明希望我如何协助。";

/// Keys in report `known` entries that carry aggregate system metadata rather
/// than a token frequency. They are parsed into dedicated fields and never
/// formatted as `<token> 出现 N 次`.
fn is_system_known_key(key: &str) -> bool {
    matches!(
        key,
        "line_count"
            | "token_count"
            | "distinct_tokens"
            | "distinct_lines"
            | "distinct_nonempty_lines"
            | "char_count"
            | "word_count"
            | "size"
            | "bytes"
            | "entry_count"
            | "file_count"
            | "page_count"
            | "width"
            | "height"
            | "version_no"
            | "attempt_no"
    )
}

/// Deterministic planner with a fixed per-call cost.
#[derive(Clone, Debug)]
pub struct MockPlanner {
    cost_per_call_usd: f64,
}

impl MockPlanner {
    pub fn new(cost_per_call_usd: f64) -> Self {
        Self { cost_per_call_usd }
    }

    /// Convenience constructor for a zero-cost offline demo.
    pub fn free() -> Self {
        Self::new(0.0)
    }

    pub fn cost_per_call_usd(&self) -> f64 {
        self.cost_per_call_usd
    }

    fn usage(&self) -> ModelUsage {
        ModelUsage {
            provider: Some(MOCK_PROVIDER.to_string()),
            model: Some(MOCK_MODEL.to_string()),
            prompt_tokens: None,
            completion_tokens: None,
            cost_usd: self.cost_per_call_usd,
            calls: 1,
            ..ModelUsage::default()
        }
    }
}

impl Default for MockPlanner {
    fn default() -> Self {
        Self::new(0.0)
    }
}

#[async_trait]
impl Planner for MockPlanner {
    fn mode(&self) -> PlannerMode {
        PlannerMode::Mock
    }

    fn name(&self) -> &str {
        "mock"
    }

    async fn decide(&self, ctx: &DecisionContext) -> Result<PlanResult, PlannerError> {
        Ok(PlanResult {
            output: build_plan(ctx),
            usage: self.usage(),
        })
    }
}

// ---------------------------------------------------------------------------
// Round detection
// ---------------------------------------------------------------------------

/// A first round has no tasks, no new or recent reports and no user messages.
///
/// Any existing task (even one still waiting for its first report) or report
/// puts us in a follow-up round, so the mock never re-creates the initial tasks
/// except on an explicit redo request.
fn is_initial_round(ctx: &DecisionContext) -> bool {
    ctx.tasks.is_empty()
        && ctx.new_reports.is_empty()
        && ctx.new_messages.is_empty()
        && ctx.recent_reports.is_empty()
}

fn latest_message(ctx: &DecisionContext) -> Option<&MessageView> {
    ctx.new_messages
        .iter()
        .rev()
        .find(|m| !m.content.trim().is_empty() || m.force_redo)
        .or_else(|| ctx.new_messages.last())
}

/// Collect every report the mock should reason about.
///
/// Concurrent tasks may report in separate decision rounds, so a round that
/// only carries one fresh report must not lose the values already confirmed by
/// the other task. We therefore start from all tasks' `latest_report` (one per
/// task) and overlay `new_reports`, where a fresh report replaces the older
/// report of the same task. Reports for tasks not present in `tasks` are
/// appended as well.
fn collect_reports(ctx: &DecisionContext) -> Vec<&ReportView> {
    let mut ordered: Vec<&ReportView> = Vec::new();
    let mut position_by_task: BTreeMap<&str, usize> = BTreeMap::new();
    for task in &ctx.tasks {
        if let Some(report) = task.latest_report.as_ref() {
            position_by_task.insert(task.id.as_str(), ordered.len());
            ordered.push(report);
        }
    }
    for report in &ctx.new_reports {
        if let Some(position) = position_by_task.get(report.task_id.as_str()) {
            ordered[*position] = report;
        } else {
            position_by_task.insert(report.task_id.as_str(), ordered.len());
            ordered.push(report);
        }
    }
    ordered
}

fn build_plan(ctx: &DecisionContext) -> PlanOutput {
    if is_initial_round(ctx) {
        return initial_plan(ctx, false);
    }

    let reports = collect_reports(ctx);
    if let Some(message) = latest_message(ctx) {
        if message.force_redo && is_redo_intent(&message.content) {
            // Explicit redo: re-issue the initial task set and let the engine
            // create new attempts. Facts/assumptions/excluded carry over.
            return initial_plan(ctx, true);
        }
        return message_plan(ctx, message, &reports);
    }
    report_plan(ctx, &reports)
}

// ---------------------------------------------------------------------------
// Initial task generation
// ---------------------------------------------------------------------------

fn text_analysis_tasks(material: &DecisionMaterial) -> Vec<TaskSpec> {
    let requirement = MaterialRequirement {
        name: material.filename.clone(),
        sha256: Some(material.sha256.clone()),
    };
    vec![
        TaskSpec {
            kind: TaskKind::TextAnalysis,
            title: "统计行数".to_string(),
            input: json!({
                "mode": "lines",
                "material_id": material.id.clone(),
                "filename": material.filename.clone(),
            }),
            requirements: vec![requirement.clone()],
        },
        TaskSpec {
            kind: TaskKind::TextAnalysis,
            title: "统计词频".to_string(),
            input: json!({
                "mode": "token_frequencies",
                "material_id": material.id.clone(),
                "filename": material.filename.clone(),
            }),
            requirements: vec![requirement],
        },
    ]
}

fn inspect_task(material: &DecisionMaterial) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Inspect,
        title: format!("检查附件 {}", material.filename),
        input: json!({}),
        requirements: vec![MaterialRequirement {
            name: material.filename.clone(),
            sha256: Some(material.sha256.clone()),
        }],
    }
}

/// Pick the text material to analyse.
///
/// The first text material in context order selects the filename. On an
/// explicit redo, the newest version of that filename is chosen so a redo
/// after re-uploading a corrected file analyses the new content instead of
/// the superseded version; first rounds follow context order literally.
fn select_text_material(
    materials: &[DecisionMaterial],
    prefer_latest_version: bool,
) -> Option<&DecisionMaterial> {
    let first = materials
        .iter()
        .find(|material| material.kind == MaterialKind::Text)?;
    if !prefer_latest_version {
        return Some(first);
    }
    materials
        .iter()
        .filter(|material| {
            material.kind == MaterialKind::Text && material.filename == first.filename
        })
        .max_by_key(|material| material.version_no)
        .or(Some(first))
}

/// Materials to inspect. First rounds inspect each context material up to the
/// limit; an explicit redo targets the newest version of each filename (in
/// first-appearance order) so superseded versions are not re-inspected.
fn inspect_targets(
    materials: &[DecisionMaterial],
    prefer_latest_version: bool,
) -> Vec<&DecisionMaterial> {
    if !prefer_latest_version {
        return materials.iter().take(MAX_INSPECT_TASKS).collect();
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut targets = Vec::new();
    for material in materials {
        if !seen.insert(material.filename.as_str()) {
            continue;
        }
        if let Some(latest) = materials
            .iter()
            .filter(|candidate| candidate.filename == material.filename)
            .max_by_key(|candidate| candidate.version_no)
        {
            targets.push(latest);
            if targets.len() >= MAX_INSPECT_TASKS {
                break;
            }
        }
    }
    targets
}

fn initial_plan(ctx: &DecisionContext, inherit_state: bool) -> PlanOutput {
    let (facts, assumptions, excluded) = if inherit_state {
        (
            merge_facts(&ctx.state.facts, ctx.state.claims.clone()),
            ctx.state.assumptions.clone(),
            ctx.state.excluded.clone(),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };

    if let Some(material) = select_text_material(&ctx.materials, inherit_state) {
        return PlanOutput {
            state_updates: None,
            facts,
            assumptions,
            excluded,
            tasks: text_analysis_tasks(material),
            conclusion: None,
            waiting: None,
        };
    }

    if !ctx.materials.is_empty() {
        let tasks = inspect_targets(&ctx.materials, inherit_state)
            .into_iter()
            .map(inspect_task)
            .collect();
        return PlanOutput {
            state_updates: None,
            facts,
            assumptions,
            excluded,
            tasks,
            conclusion: None,
            waiting: None,
        };
    }

    PlanOutput {
        state_updates: None,
        facts,
        assumptions,
        excluded,
        tasks: Vec::new(),
        conclusion: Some(NO_MATERIAL_CONCLUSION.to_string()),
        waiting: Some(awaiting_user_hint()),
    }
}

// ---------------------------------------------------------------------------
// Report knowledge
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ReportKnowledge {
    line_count: Option<i64>,
    token_count: Option<i64>,
    distinct_tokens: Option<i64>,
    distinct_lines: Option<i64>,
    /// Token frequencies, excluding aggregate system keys, sorted by token.
    tokens: BTreeMap<String, i64>,
}

impl ReportKnowledge {
    fn from_numbers(mut numbers: BTreeMap<String, i64>) -> Self {
        let line_count = numbers.remove("line_count");
        let token_count = numbers.remove("token_count");
        let distinct_tokens = numbers.remove("distinct_tokens");
        let distinct_lines = numbers.remove("distinct_lines");
        numbers.retain(|key, _| !is_system_known_key(key));
        Self {
            line_count,
            token_count,
            distinct_tokens,
            distinct_lines,
            tokens: numbers,
        }
    }

    fn has_summary_values(&self) -> bool {
        self.line_count.is_some() || !self.tokens.is_empty() || self.distinct_tokens.is_some()
    }
}

/// Parse all numeric `key=value` entries from a report's `known` list.
///
/// Uses `rsplit_once('=')` so a token that itself contains `=` still parses
/// with its full name. Non-numeric entries (for example `mode=lines`) are
/// ignored.
fn parse_known_numbers(known: &[String]) -> BTreeMap<String, i64> {
    let mut numbers = BTreeMap::new();
    for entry in known {
        let entry = entry.trim();
        let Some((key, raw_value)) = entry.rsplit_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let raw_value = raw_value.trim();
        let parsed = raw_value.parse::<i64>().ok().or_else(|| {
            raw_value
                .parse::<u64>()
                .ok()
                .and_then(|v| i64::try_from(v).ok())
        });
        if let Some(value) = parsed {
            numbers.insert(key.to_string(), value);
        }
    }
    numbers
}

/// Aggregate numbers from completed reports; later reports win for the same
/// key. Failed or waiting reports never contribute confirmed facts.
fn collect_knowledge(reports: &[&ReportView]) -> ReportKnowledge {
    let mut numbers = BTreeMap::new();
    for report in reports
        .iter()
        .filter(|report| report.status == ReportStatus::Completed)
    {
        for (key, value) in parse_known_numbers(&report.known) {
            numbers.insert(key, value);
        }
    }
    ReportKnowledge::from_numbers(numbers)
}

/// Reconstruct known values from previously confirmed state facts.
///
/// This is a fallback for rounds where reports are not repeated in the
/// context (for example a follow-up question after the reports were already
/// folded into state, or a round that only carries one of several reports).
/// Values from the current reports always take precedence.
fn knowledge_from_state(facts: &[String]) -> ReportKnowledge {
    let mut knowledge = ReportKnowledge::default();
    for fact in facts {
        let fact = fact.trim();
        if let Some(raw) = fact.strip_prefix("行数：") {
            if let Ok(value) = raw.trim().parse::<i64>() {
                knowledge.line_count = Some(value);
            }
        } else if let Some(raw) = fact.strip_prefix("不同内容数量：") {
            if let Ok(value) = raw.trim().parse::<i64>() {
                knowledge.distinct_tokens = Some(value);
            }
        } else if let Some(raw) = fact.strip_prefix("词元总数：") {
            if let Ok(value) = raw.trim().parse::<i64>() {
                knowledge.token_count = Some(value);
            }
        } else if let Some(raw) = fact.strip_prefix("不同行数：") {
            if let Ok(value) = raw.trim().parse::<i64>() {
                knowledge.distinct_lines = Some(value);
            }
        } else if let Some((token, raw_count)) = fact.rsplit_once(" 出现 ") {
            let token = token.trim();
            let raw_count = raw_count.trim().strip_suffix('次').map(str::trim);
            if let (false, Some(raw_count)) = (token.is_empty(), raw_count) {
                if let Ok(value) = raw_count.parse::<i64>() {
                    knowledge.tokens.insert(token.to_string(), value);
                }
            }
        }
    }
    knowledge
}

/// Overlay current-round knowledge on top of values recovered from state.
fn merge_knowledge(primary: ReportKnowledge, fallback: ReportKnowledge) -> ReportKnowledge {
    let mut tokens = fallback.tokens;
    tokens.extend(primary.tokens);
    ReportKnowledge {
        line_count: primary.line_count.or(fallback.line_count),
        token_count: primary.token_count.or(fallback.token_count),
        distinct_tokens: primary.distinct_tokens.or(fallback.distinct_tokens),
        distinct_lines: primary.distinct_lines.or(fallback.distinct_lines),
        tokens,
    }
}

/// Confirmed facts derived from report values, in a stable order.
fn knowledge_facts(knowledge: &ReportKnowledge) -> Vec<String> {
    let mut facts = Vec::new();
    if let Some(n) = knowledge.line_count {
        facts.push(format!("行数：{n}"));
    }
    if let Some(n) = knowledge.distinct_tokens {
        facts.push(format!("不同内容数量：{n}"));
    }
    for (token, count) in &knowledge.tokens {
        facts.push(format!("{token} 出现 {count} 次"));
    }
    if let Some(n) = knowledge.token_count {
        facts.push(format!("词元总数：{n}"));
    }
    if let Some(n) = knowledge.distinct_lines {
        facts.push(format!("不同行数：{n}"));
    }
    facts
}

/// One-sentence summary for report-driven rounds, for example
/// `已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。`
///
/// Only available values are included; the token count and distinct line count
/// never appear here so the demo summary stays compact.
fn knowledge_summary(knowledge: &ReportKnowledge) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(n) = knowledge.line_count {
        parts.push(format!("行数 {n}"));
    }
    for (token, count) in &knowledge.tokens {
        parts.push(format!("{token} 出现 {count} 次"));
    }
    if let Some(n) = knowledge.distinct_tokens {
        parts.push(format!("不同内容 {n} 种"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("已确认：{}。", parts.join("；")))
    }
}

fn report_title(ctx: &DecisionContext, report: &ReportView) -> String {
    if let Some(title) = report.task_title.as_deref() {
        let cleaned = clean_text(title, 80);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    for task in &ctx.tasks {
        if task.id == report.task_id {
            let cleaned = clean_text(&task.title, 80);
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    let fallback = clean_text(&report.task_id, 80);
    if fallback.is_empty() {
        "未命名任务".to_string()
    } else {
        fallback
    }
}

fn clean_text(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    util::truncate_chars(&collapsed, max_chars)
}

fn report_error_text(report: &ReportView) -> Option<String> {
    if let Some(error) = report.error.as_deref() {
        let cleaned = clean_text(error, 160);
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    let cleaned = clean_text(&report.summary, 160);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn waiting_material_detail(report: &ReportView) -> String {
    let mut parts: Vec<String> = report
        .blockers
        .iter()
        .map(|blocker| clean_text(&blocker.message, 120))
        .filter(|message| !message.is_empty())
        .collect();
    if parts.is_empty() {
        if let Some(error) = report_error_text(report) {
            parts.push(error);
        }
    }
    if parts.is_empty() {
        "缺少所需附件".to_string()
    } else {
        clean_text(&parts.join("；"), 240)
    }
}

fn describe_report(title: &str, detail: Option<String>) -> String {
    match detail {
        Some(detail) if !detail.is_empty() => format!("{title}（{detail}）"),
        _ => title.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Report-driven rounds
// ---------------------------------------------------------------------------

fn report_plan(ctx: &DecisionContext, reports: &[&ReportView]) -> PlanOutput {
    let base_facts = merge_facts(&ctx.state.facts, ctx.state.claims.clone());
    let assumptions = ctx.state.assumptions.clone();
    let excluded = ctx.state.excluded.clone();

    let state_statements = merge_facts(&ctx.state.facts, ctx.state.claims.clone());
    let knowledge = merge_knowledge(
        collect_knowledge(reports),
        knowledge_from_state(&state_statements),
    );
    let facts = merge_facts(&base_facts, knowledge_facts(&knowledge));
    let summary = knowledge_summary(&knowledge);

    let mut failures = Vec::new();
    let mut waiting_materials = Vec::new();
    let mut incomplete = Vec::new();

    for report in reports {
        let title = report_title(ctx, report);
        match report.status {
            ReportStatus::Completed => {}
            ReportStatus::Failed => {
                failures.push(describe_report(&title, report_error_text(report)));
            }
            ReportStatus::WaitingMaterial => {
                let detail = waiting_material_detail(report);
                waiting_materials.push(describe_report(&title, Some(detail)));
            }
            ReportStatus::Cancelled | ReportStatus::Interrupted => {
                let label = if report.status == ReportStatus::Cancelled {
                    "任务已取消"
                } else {
                    "任务中断"
                };
                let detail = match report_error_text(report) {
                    Some(reason) => format!("{label}：{reason}"),
                    None => label.to_string(),
                };
                incomplete.push(describe_report(&title, Some(detail)));
            }
        }
    }

    let mut sentences = Vec::new();
    if !failures.is_empty() {
        sentences.push(format!("部分任务失败：{}。", failures.join("；")));
    }
    if !waiting_materials.is_empty() {
        sentences.push(format!("任务等待材料：{}。", waiting_materials.join("；")));
    }
    if !incomplete.is_empty() {
        sentences.push(format!("部分任务未完成：{}。", incomplete.join("；")));
    }
    if let Some(summary) = &summary {
        sentences.push(summary.clone());
    }

    let waiting = if !failures.is_empty() {
        Some(WaitingHint {
            code: "blocked".to_string(),
            message: "部分任务失败，等待补充或重试。".to_string(),
        })
    } else if !waiting_materials.is_empty() {
        Some(WaitingHint {
            code: "missing_material".to_string(),
            message: "缺少任务所需附件，等待补充。".to_string(),
        })
    } else if !incomplete.is_empty() {
        Some(WaitingHint {
            code: "blocked".to_string(),
            message: "部分任务未完成，等待重试或补充。".to_string(),
        })
    } else if knowledge.has_summary_values() {
        None
    } else if reports.is_empty() {
        Some(WaitingHint {
            code: "awaiting_user".to_string(),
            message: "等待任务结果或补充说明".to_string(),
        })
    } else {
        Some(WaitingHint {
            code: "awaiting_user".to_string(),
            message: "报告未包含可汇总的数值结果，等待补充说明".to_string(),
        })
    };

    let conclusion = if !sentences.is_empty() {
        Some(sentences.join(""))
    } else if reports.is_empty() {
        Some("目前没有可用的报告结果，等待任务完成或补充说明。".to_string())
    } else {
        Some("报告已完成，但未包含可汇总的数值结果，请补充说明需求。".to_string())
    };

    PlanOutput {
        state_updates: None,
        facts,
        assumptions,
        excluded,
        tasks: Vec::new(),
        conclusion,
        waiting,
    }
}

// ---------------------------------------------------------------------------
// Message-driven rounds
// ---------------------------------------------------------------------------

/// Inherited state plus helpers to build an answer-only plan.
struct PlanParts {
    base_facts: Vec<String>,
    assumptions: Vec<String>,
    excluded: Vec<String>,
}

impl PlanParts {
    fn from_ctx(ctx: &DecisionContext) -> Self {
        Self {
            base_facts: merge_facts(&ctx.state.facts, ctx.state.claims.clone()),
            assumptions: ctx.state.assumptions.clone(),
            excluded: ctx.state.excluded.clone(),
        }
    }

    fn answer(
        self,
        extra_facts: Vec<String>,
        conclusion: String,
        waiting: Option<WaitingHint>,
    ) -> PlanOutput {
        PlanOutput {
            state_updates: None,
            facts: merge_facts(&self.base_facts, extra_facts),
            assumptions: self.assumptions,
            excluded: self.excluded,
            tasks: Vec::new(),
            conclusion: Some(conclusion),
            waiting,
        }
    }
}

fn awaiting_user_hint() -> WaitingHint {
    WaitingHint {
        code: "awaiting_user".to_string(),
        message: "等待补充材料或说明".to_string(),
    }
}

fn is_redo_intent(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "重做",
        "重新做",
        "重跑",
        "重新分析",
        "重新统计",
        "重新来过",
        "重新来",
        "重新计算",
        "重新算",
        "重新跑",
        "重新运行",
        "重新执行",
        "重新检查",
        "重新检测",
        "redo",
        "re-do",
        "rerun",
        "re-run",
        "reanalyze",
        "re-analyze",
        "start over",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

fn is_distinct_intent(message_lower: &str) -> bool {
    [
        "不同内容",
        "不同的内容",
        "不一样的内容",
        "不重复的内容",
        "多少种",
        "几种",
        "去重",
        "不重复",
        "distinct",
        "unique",
        "种类",
    ]
    .iter()
    .any(|keyword| message_lower.contains(keyword))
}

fn is_lines_intent(message_lower: &str) -> bool {
    [
        "行数",
        "多少行",
        "几行",
        "lines",
        "line count",
        "how many lines",
    ]
    .iter()
    .any(|keyword| message_lower.contains(keyword))
}

fn is_frequency_intent(message_lower: &str) -> bool {
    [
        "词频",
        "出现次数",
        "出现几次",
        "出现",
        "频率",
        "次数",
        "frequency",
        "frequencies",
        "freq",
        "occurrence",
        "occurrences",
        "appear",
        "appears",
        "appeared",
        "how many times",
    ]
    .iter()
    .any(|keyword| message_lower.contains(keyword))
}

fn is_word_boundary_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Find `needle` in `haystack` where both ends sit on non-word boundaries.
fn find_token_occurrence(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut from = 0usize;
    while from <= haystack.len() {
        let Some(relative) = haystack[from..].find(needle) else {
            break;
        };
        let start = from + relative;
        let end = start + needle.len();
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .map(|c| !is_word_boundary_char(c))
            .unwrap_or(true);
        let after_ok = haystack[end..]
            .chars()
            .next()
            .map(|c| !is_word_boundary_char(c))
            .unwrap_or(true);
        if before_ok && after_ok {
            return Some(start);
        }
        from = end;
    }
    None
}

fn mentions_token(message: &str, token: &str) -> bool {
    if find_token_occurrence(message, token).is_some() {
        return true;
    }
    if token.is_ascii() {
        let lowered_message = message.to_lowercase();
        let lowered_token = token.to_lowercase();
        return find_token_occurrence(&lowered_message, &lowered_token).is_some();
    }
    false
}

fn mentioned_tokens<'a>(
    message: &str,
    tokens: &'a BTreeMap<String, i64>,
) -> Vec<(&'a String, &'a i64)> {
    // Exact, boundary-aware matches first; only fall back to case-insensitive
    // matching when no exact token was named.
    let exact: Vec<(&String, &i64)> = tokens
        .iter()
        .filter(|(token, _)| find_token_occurrence(message, token).is_some())
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    tokens
        .iter()
        .filter(|(token, _)| token.is_ascii() && mentions_token(message, token))
        .collect()
}

fn facts_summary(facts: &[String]) -> Option<String> {
    let parts: Vec<&str> = facts
        .iter()
        .map(|fact| fact.trim().trim_end_matches(['。', '；', ';']))
        .filter(|fact| !fact.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(format!("已确认：{}。", parts.join("；")))
    }
}

fn message_plan(
    ctx: &DecisionContext,
    message: &MessageView,
    reports: &[&ReportView],
) -> PlanOutput {
    let content = message.content.trim();
    let lower = content.to_lowercase();
    let state_statements = merge_facts(&ctx.state.facts, ctx.state.claims.clone());
    let knowledge = merge_knowledge(
        collect_knowledge(reports),
        knowledge_from_state(&state_statements),
    );
    let parts = PlanParts::from_ctx(ctx);

    if is_distinct_intent(&lower) {
        if let Some(count) = knowledge.distinct_tokens.or(knowledge.distinct_lines) {
            let conclusion = format!("不同内容的数量是 {count}。");
            let fact = format!("不同内容数量：{count}");
            return parts.answer(vec![fact], conclusion, None);
        }
        return parts.answer(
            Vec::new(),
            "目前还没有可用的不同内容统计结果，请等待分析任务完成或补充材料。".to_string(),
            Some(awaiting_user_hint()),
        );
    }

    if is_lines_intent(&lower) {
        if let Some(count) = knowledge.line_count {
            let conclusion = format!("文件共有 {count} 行。");
            let fact = format!("行数：{count}");
            return parts.answer(vec![fact], conclusion, None);
        }
        return parts.answer(
            Vec::new(),
            "目前还没有可用的行数统计结果，请等待分析任务完成或补充材料。".to_string(),
            Some(awaiting_user_hint()),
        );
    }

    if is_frequency_intent(&lower) || !mentioned_tokens(content, &knowledge.tokens).is_empty() {
        let mentioned = mentioned_tokens(content, &knowledge.tokens);
        let has_mentioned = !mentioned.is_empty();
        let selected: Vec<(&String, &i64)> = if mentioned.is_empty() {
            knowledge.tokens.iter().collect()
        } else {
            mentioned
        };
        if !selected.is_empty() {
            let mut answer_parts = Vec::with_capacity(selected.len());
            let mut facts = Vec::with_capacity(selected.len());
            for (token, count) in selected {
                let piece = format!("{token} 出现 {count} 次");
                facts.push(piece.clone());
                answer_parts.push(piece);
            }
            let conclusion = if has_mentioned {
                format!("{}。", answer_parts.join("；"))
            } else {
                format!("词频统计：{}。", answer_parts.join("，"))
            };
            return parts.answer(facts, conclusion, None);
        }
        return parts.answer(
            Vec::new(),
            "目前还没有可用的词频结果，请等待分析任务完成或补充材料。".to_string(),
            Some(awaiting_user_hint()),
        );
    }

    // General question: summarise what is known, or ask for clarification.
    if let Some(summary) = knowledge_summary(&knowledge) {
        return parts.answer(knowledge_facts(&knowledge), summary, None);
    }
    let derived = knowledge_facts(&knowledge);
    if let Some(summary) = facts_summary(&derived) {
        return parts.answer(derived, summary, None);
    }
    if let Some(summary) = facts_summary(&parts.base_facts) {
        return parts.answer(Vec::new(), summary, None);
    }
    parts.answer(
        Vec::new(),
        "目前没有可用的统计结果。请说明希望我如何协助，或补充材料。".to_string(),
        Some(awaiting_user_hint()),
    )
}

fn merge_facts<I>(base: &[String], extra: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut out: Vec<String> = Vec::new();
    for item in base.iter().cloned().chain(extra) {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WorkflowConfig;
    use crate::types::{
        Blocker, FactState, MaterialKind, PlanOutput, ProbeResult, ReportStatus, TaskContext,
        TaskStatus, UsageView, WaitingCode,
    };
    use crate::workflow::{planner_from_config, PlannerMode};
    use serde_json::Value;

    fn sha(seed: char) -> String {
        seed.to_string().repeat(64)
    }

    fn text_material(id: &str, filename: &str) -> DecisionMaterial {
        DecisionMaterial {
            id: id.to_string(),
            filename: filename.to_string(),
            sha256: sha('a'),
            size: 16,
            kind: MaterialKind::Text,
            version_no: 1,
            share_allowed: true,
            probe: ProbeResult::default(),
            excerpt: Some("alpha\nbeta\nalpha\n".to_string()),
        }
    }

    fn text_material_version(
        id: &str,
        filename: &str,
        sha_seed: char,
        version_no: i64,
    ) -> DecisionMaterial {
        let mut material = text_material(id, filename);
        material.sha256 = sha(sha_seed);
        material.version_no = version_no;
        material
    }

    fn other_material(id: &str, filename: &str, kind: MaterialKind) -> DecisionMaterial {
        DecisionMaterial {
            id: id.to_string(),
            filename: filename.to_string(),
            sha256: sha('b'),
            size: 64,
            kind,
            version_no: 1,
            share_allowed: false,
            probe: ProbeResult::default(),
            excerpt: None,
        }
    }

    fn report(
        id: &str,
        task_id: &str,
        task_title: &str,
        status: ReportStatus,
        summary: &str,
        known: &[&str],
    ) -> ReportView {
        ReportView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            task_id: task_id.to_string(),
            task_title: Some(task_title.to_string()),
            attempt_id: format!("att_{id}"),
            status,
            summary: summary.to_string(),
            known: known.iter().map(|s| s.to_string()).collect(),
            unknown: Vec::new(),
            blockers: Vec::new(),
            error: None,
            snapshot_id: None,
            log_path: None,
            late: false,
            processed_round: None,
            candidates: Vec::new(),
            created_at: "2026-01-01T00:00:01.000Z".to_string(),
        }
    }

    fn task(id: &str, title: &str, latest_report: Option<ReportView>) -> TaskContext {
        let kind = if title.contains("附件") {
            TaskKind::Inspect
        } else {
            TaskKind::TextAnalysis
        };
        TaskContext {
            id: id.to_string(),
            kind,
            title: title.to_string(),
            status: TaskStatus::Completed,
            input: json!({}),
            requirements: Vec::new(),
            attempt_count: 1,
            current_attempt_id: Some(format!("att_{id}")),
            suppressed_count: 0,
            latest_report,
        }
    }

    fn message(content: &str, force_redo: bool) -> MessageView {
        MessageView {
            id: "msg_1".to_string(),
            request_id: Some("req_1".to_string()),
            role: "user".to_string(),
            kind: "follow_up".to_string(),
            content: content.to_string(),
            force_redo,
            grant_retry: false,
            processed_round: None,
            reused_conclusion_id: None,
            created_at: "2026-01-01T00:00:02.000Z".to_string(),
        }
    }

    fn context(
        materials: Vec<DecisionMaterial>,
        tasks: Vec<TaskContext>,
        new_reports: Vec<ReportView>,
        new_messages: Vec<MessageView>,
    ) -> DecisionContext {
        DecisionContext {
            knowledge: Vec::new(),
            problem_id: "p1".to_string(),
            title: "测试题目".to_string(),
            target: "请分析附件".to_string(),
            target_revision: 1,
            planning_reason: "test".to_string(),
            materials,
            tasks,
            new_reports,
            recent_reports: Vec::new(),
            new_messages,
            candidates: Vec::new(),
            state: FactState::default(),
            recent_conclusions: Vec::new(),
            fingerprints: Vec::new(),
            conflicts: Vec::new(),
            sources: Vec::new(),
            retry_granted: false,
            usage: UsageView::default(),
            now: "2026-01-01T00:00:03.000Z".to_string(),
        }
    }

    fn lines_report() -> ReportView {
        report(
            "r_lines",
            "t_lines",
            "统计行数",
            ReportStatus::Completed,
            "文件 notes.txt 共 3 行（保留末尾换行语义）。",
            &["mode=lines", "line_count=3"],
        )
    }

    fn freq_report() -> ReportView {
        report(
            "r_freq",
            "t_freq",
            "统计词频",
            ReportStatus::Completed,
            "文件 notes.txt 词频：alpha 2 次、beta 1 次。",
            &[
                "mode=token_frequencies",
                "token_count=3",
                "distinct_tokens=2",
                "distinct_lines=2",
                "alpha=2",
                "beta=1",
            ],
        )
    }

    fn demo_tasks() -> Vec<TaskContext> {
        vec![
            task("t_lines", "统计行数", Some(lines_report())),
            task("t_freq", "统计词频", Some(freq_report())),
        ]
    }

    fn demo_reports() -> Vec<ReportView> {
        vec![lines_report(), freq_report()]
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime")
            .block_on(future)
    }

    fn run(ctx: &DecisionContext) -> PlanResult {
        let planner = MockPlanner::new(0.01);
        block_on(planner.decide(ctx)).expect("mock planner never fails")
    }

    fn run_plan(ctx: &DecisionContext) -> PlanOutput {
        run(ctx).output
    }

    fn assert_no_tasks(plan: &PlanOutput) {
        assert!(plan.tasks.is_empty(), "unexpected tasks: {:?}", plan.tasks);
    }

    #[test]
    fn mock_metadata_and_usage() {
        let planner = MockPlanner::new(0.0125);
        assert_eq!(planner.mode(), PlannerMode::Mock);
        assert_eq!(planner.name(), "mock");
        assert_eq!(planner.cost_per_call_usd(), 0.0125);
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![],
            vec![],
            vec![],
        );
        let result = block_on(planner.decide(&ctx)).expect("mock planner never fails");
        assert_eq!(result.usage.provider.as_deref(), Some("mock"));
        assert_eq!(result.usage.model.as_deref(), Some("baton-mock"));
        assert_eq!(result.usage.calls, 1);
        assert_eq!(result.usage.cost_usd, 0.0125);
        assert!(result.usage.prompt_tokens.is_none());
        assert!(result.usage.completion_tokens.is_none());
        // Follow-up rounds also charge exactly one mock call.
        let follow_up = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("不同内容的数量是多少？", false)],
        );
        let result = block_on(planner.decide(&follow_up)).expect("mock planner never fails");
        assert_eq!(result.usage.calls, 1);
        assert_eq!(result.usage.cost_usd, 0.0125);
    }

    #[test]
    fn first_round_generates_exactly_two_text_analysis_tasks() {
        let material = text_material("m1", "notes.txt");
        let ctx = context(vec![material.clone()], vec![], vec![], vec![]);
        let plan = run_plan(&ctx);

        assert_eq!(plan.tasks.len(), 2);
        let expected_requirement = MaterialRequirement {
            name: "notes.txt".to_string(),
            sha256: Some(material.sha256.clone()),
        };

        let lines = &plan.tasks[0];
        assert_eq!(lines.kind, TaskKind::TextAnalysis);
        assert_eq!(lines.title, "统计行数");
        assert_eq!(
            lines.input,
            json!({"mode": "lines", "material_id": "m1", "filename": "notes.txt"})
        );
        assert_eq!(lines.requirements, vec![expected_requirement.clone()]);

        let freq = &plan.tasks[1];
        assert_eq!(freq.kind, TaskKind::TextAnalysis);
        assert_eq!(freq.title, "统计词频");
        assert_eq!(
            freq.input,
            json!({"mode": "token_frequencies", "material_id": "m1", "filename": "notes.txt"})
        );
        assert_eq!(freq.requirements, vec![expected_requirement]);

        assert!(plan.facts.is_empty());
        assert!(plan.assumptions.is_empty());
        assert!(plan.excluded.is_empty());
        assert!(plan.conclusion.is_none());
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn first_text_material_wins_over_other_materials() {
        let ctx = context(
            vec![
                other_material("m_elf", "chall", MaterialKind::Elf),
                text_material("m_text", "first.txt"),
                text_material("m_text2", "second.txt"),
            ],
            vec![],
            vec![],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_eq!(plan.tasks.len(), 2);
        assert_eq!(plan.tasks[0].input["material_id"], "m_text");
        assert_eq!(plan.tasks[1].input["material_id"], "m_text");
    }

    #[test]
    fn report_round_aggregates_facts_and_conclusion() {
        let mut ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            demo_reports(),
            vec![],
        );
        ctx.state = FactState {
            facts: vec!["既有事实：题目提供线索".to_string()],
            claims: Vec::new(),
            assumptions: vec!["假设 A".to_string()],
            excluded: vec!["排除 B".to_string()],
        };
        let plan = run_plan(&ctx);

        assert_no_tasks(&plan);
        assert!(plan.waiting.is_none());
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        assert_eq!(plan.facts[0], "既有事实：题目提供线索");
        for expected in [
            "行数：3",
            "不同内容数量：2",
            "alpha 出现 2 次",
            "beta 出现 1 次",
            "词元总数：3",
            "不同行数：2",
        ] {
            assert!(
                plan.facts.iter().any(|fact| fact == expected),
                "missing fact {expected}: {:?}",
                plan.facts
            );
        }
        assert_eq!(plan.facts.len(), 1 + 6);
        assert_eq!(plan.assumptions, vec!["假设 A".to_string()]);
        assert_eq!(plan.excluded, vec!["排除 B".to_string()]);
        // System metadata keys must never be formatted as token frequencies.
        assert!(!plan.facts.iter().any(|fact| fact.contains("token_count")));
        assert!(!plan.facts.iter().any(|fact| fact.contains("出现 3 次")));
    }

    #[test]
    fn report_round_falls_back_to_task_latest_reports() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn fresh_report_overrides_same_task_and_other_latest_reports_are_kept() {
        let newer = report(
            "r_lines_new",
            "t_lines",
            "统计行数",
            ReportStatus::Completed,
            "文件 notes.txt 共 5 行。",
            &["line_count=5"],
        );
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![newer],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 5；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        assert!(plan.facts.iter().any(|fact| fact == "行数：5"));
        assert!(!plan.facts.iter().any(|fact| fact == "行数：3"));
        assert!(plan.facts.iter().any(|fact| fact == "alpha 出现 2 次"));
    }

    #[test]
    fn batched_report_arrivals_keep_full_conclusion() {
        // Round 1: only the line-count report has arrived.
        let line_task = task("t_lines", "统计行数", Some(lines_report()));
        let ctx1 = context(
            vec![text_material("m1", "notes.txt")],
            vec![line_task.clone(), task("t_freq", "统计词频", None)],
            vec![lines_report()],
            vec![],
        );
        let plan1 = run_plan(&ctx1);
        assert_eq!(plan1.conclusion.as_deref(), Some("已确认：行数 3。"));
        assert!(plan1.waiting.is_none());
        assert_eq!(plan1.facts, vec!["行数：3".to_string()]);

        // Round 2: the token-frequency report arrives; the line report is only
        // on the other task's latest_report, not in new_reports.
        let mut ctx2 = context(
            vec![text_material("m1", "notes.txt")],
            vec![line_task, task("t_freq", "统计词频", Some(freq_report()))],
            vec![freq_report()],
            vec![],
        );
        ctx2.state.facts = plan1.facts;
        let plan2 = run_plan(&ctx2);
        assert_eq!(
            plan2.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        for expected in [
            "行数：3",
            "不同内容数量：2",
            "alpha 出现 2 次",
            "beta 出现 1 次",
        ] {
            assert!(
                plan2.facts.iter().any(|fact| fact == expected),
                "missing {expected}: {:?}",
                plan2.facts
            );
        }
        assert_eq!(
            plan2
                .facts
                .iter()
                .filter(|fact| fact.as_str() == "行数：3")
                .count(),
            1
        );
        assert!(plan2.waiting.is_none());
    }

    #[test]
    fn state_facts_fill_in_values_missing_from_current_reports() {
        let mut ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![task("t_freq", "统计词频", Some(freq_report()))],
            vec![freq_report()],
            vec![],
        );
        ctx.state.facts = vec!["行数：3".to_string()];
        let plan = run_plan(&ctx);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        assert!(plan.facts.contains(&"行数：3".to_string()));
        assert_eq!(
            plan.facts
                .iter()
                .filter(|fact| fact.as_str() == "行数：3")
                .count(),
            1
        );
    }

    #[test]
    fn follow_up_can_answer_from_confirmed_state_facts_without_reports() {
        let state = FactState {
            facts: vec![
                "行数：3".to_string(),
                "不同内容数量：2".to_string(),
                "alpha 出现 2 次".to_string(),
                "beta 出现 1 次".to_string(),
            ],
            claims: vec![],
            assumptions: vec![],
            excluded: vec![],
        };

        let make_ctx = |question: &str| {
            let mut ctx = context(vec![], vec![], vec![], vec![message(question, false)]);
            ctx.state = state.clone();
            ctx
        };

        let distinct = run_plan(&make_ctx("不同内容的数量是多少？"));
        assert_no_tasks(&distinct);
        assert_eq!(distinct.conclusion.as_deref(), Some("不同内容的数量是 2。"));
        assert!(distinct.facts.contains(&"不同内容数量：2".to_string()));
        assert!(distinct.waiting.is_none());

        let lines = run_plan(&make_ctx("文件一共有多少行？"));
        assert_no_tasks(&lines);
        assert_eq!(lines.conclusion.as_deref(), Some("文件共有 3 行。"));

        let frequency = run_plan(&make_ctx("alpha 出现几次？"));
        assert_no_tasks(&frequency);
        assert_eq!(frequency.conclusion.as_deref(), Some("alpha 出现 2 次。"));

        let general = run_plan(&make_ctx("请总结一下目前的结果"));
        assert_no_tasks(&general);
        assert_eq!(
            general.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
    }

    #[test]
    fn facts_are_deduped_against_inherited_state() {
        let mut ctx = context(demo_tasks_materials(), demo_tasks(), demo_reports(), vec![]);
        ctx.state.facts = vec![
            "行数：3".to_string(),
            "alpha 出现 2 次".to_string(),
            "行数：3".to_string(),
        ];
        let plan = run_plan(&ctx);
        assert_eq!(
            plan.facts
                .iter()
                .filter(|fact| fact.as_str() == "行数：3")
                .count(),
            1
        );
        assert_eq!(
            plan.facts
                .iter()
                .filter(|fact| fact.as_str() == "alpha 出现 2 次")
                .count(),
            1
        );
    }

    fn demo_tasks_materials() -> Vec<DecisionMaterial> {
        vec![text_material("m1", "notes.txt")]
    }

    #[test]
    fn follow_up_distinct_question_answers_two_without_new_tasks() {
        let mut ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("不同内容的数量是多少？", false)],
        );
        ctx.state = FactState {
            facts: vec!["既有事实：题目提供线索".to_string()],
            claims: Vec::new(),
            assumptions: vec!["假设 A".to_string()],
            excluded: vec!["排除 B".to_string()],
        };
        let plan = run_plan(&ctx);

        assert_no_tasks(&plan);
        assert_eq!(plan.conclusion.as_deref(), Some("不同内容的数量是 2。"));
        assert!(plan.facts.contains(&"不同内容数量：2".to_string()));
        assert!(plan.facts.contains(&"既有事实：题目提供线索".to_string()));
        assert_eq!(plan.assumptions, vec!["假设 A".to_string()]);
        assert_eq!(plan.excluded, vec!["排除 B".to_string()]);
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn distinct_question_falls_back_to_distinct_lines() {
        let report = report(
            "r_freq",
            "t_freq",
            "统计词频",
            ReportStatus::Completed,
            "词频",
            &["mode=token_frequencies", "distinct_lines=4", "alpha=2"],
        );
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![task("t_freq", "统计词频", Some(report))],
            vec![],
            vec![message("去重后一共有多少种？", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(plan.conclusion.as_deref(), Some("不同内容的数量是 4。"));
        assert!(plan.facts.contains(&"不同内容数量：4".to_string()));
    }

    #[test]
    fn follow_up_lines_question_uses_line_count() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("文件一共有多少行？", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(plan.conclusion.as_deref(), Some("文件共有 3 行。"));
        assert!(plan.facts.contains(&"行数：3".to_string()));
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn follow_up_frequency_question_answers_matching_tokens() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("alpha 出现几次？", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(plan.conclusion.as_deref(), Some("alpha 出现 2 次。"));
        assert!(plan.facts.contains(&"alpha 出现 2 次".to_string()));
        assert!(plan.waiting.is_none());

        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("请总结一下词频", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let conclusion = plan.conclusion.unwrap();
        assert!(conclusion.contains("alpha 出现 2 次"), "{conclusion}");
        assert!(conclusion.contains("beta 出现 1 次"), "{conclusion}");
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn follow_up_general_question_returns_summary() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("请总结目前的结果", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn follow_up_without_any_data_asks_user_and_creates_nothing() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![task("t_lines", "统计行数", None)],
            vec![],
            vec![message("请帮我看看这是什么", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert!(plan.conclusion.is_some());
        assert!(plan.waiting.is_some());
        assert_eq!(plan.waiting.unwrap().code, "awaiting_user");
    }

    #[test]
    fn first_round_does_not_duplicate_tasks_when_only_a_message_arrives() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![],
            vec![],
            vec![message("不同内容的数量是多少？", false)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let waiting = plan.waiting.expect("asks the user");
        assert_eq!(waiting.code, WaitingCode::AwaitingUser.as_str());
    }

    #[test]
    fn failed_report_is_explained_and_keeps_successful_facts() {
        let mut failed = report(
            "r_freq_bad",
            "t_freq",
            "统计词频",
            ReportStatus::Failed,
            "任务失败",
            &[],
        );
        failed.error = Some("模拟磁盘错误".to_string());
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![
                task("t_lines", "统计行数", Some(lines_report())),
                task("t_freq", "统计词频", Some(failed.clone())),
            ],
            vec![lines_report(), failed],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let conclusion = plan.conclusion.unwrap();
        assert!(conclusion.contains("部分任务失败"), "{conclusion}");
        assert!(conclusion.contains("统计词频"), "{conclusion}");
        assert!(conclusion.contains("模拟磁盘错误"), "{conclusion}");
        assert!(conclusion.contains("已确认：行数 3"), "{conclusion}");
        let waiting = plan.waiting.expect("failure must wait for the human");
        assert_eq!(waiting.code, "blocked");
        assert!(plan.facts.contains(&"行数：3".to_string()));
        assert!(!plan.facts.iter().any(|fact| fact.starts_with("alpha ")));
    }

    #[test]
    fn failed_report_without_other_results_still_waits() {
        let mut failed = report(
            "r_lines_bad",
            "t_lines",
            "统计行数",
            ReportStatus::Failed,
            "任务失败",
            &[],
        );
        failed.task_title = None;
        failed.error = Some("找不到文件".to_string());
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![task("t_lines", "统计行数", Some(failed.clone()))],
            vec![failed],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let conclusion = plan.conclusion.unwrap();
        assert!(conclusion.contains("统计行数"), "{conclusion}");
        assert!(conclusion.contains("找不到文件"), "{conclusion}");
        assert_eq!(plan.waiting.unwrap().code, "blocked");
    }

    #[test]
    fn waiting_material_report_is_not_redispatched() {
        let mut waiting = report(
            "r_missing",
            "t_inspect",
            "检查附件 missing.txt",
            ReportStatus::WaitingMaterial,
            "缺少附件",
            &[],
        );
        waiting.blockers = vec![Blocker::missing_material("missing.txt", Some(&sha('c')))];
        let ctx = context(
            vec![other_material(
                "m_missing",
                "missing.txt",
                MaterialKind::Other,
            )],
            vec![
                task("t_lines", "统计行数", Some(lines_report())),
                task("t_inspect", "检查附件 missing.txt", Some(waiting.clone())),
            ],
            vec![lines_report(), waiting],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let conclusion = plan.conclusion.unwrap();
        assert!(conclusion.contains("任务等待材料"), "{conclusion}");
        assert!(conclusion.contains("检查附件 missing.txt"), "{conclusion}");
        assert!(conclusion.contains("缺少附件 missing.txt"), "{conclusion}");
        assert!(conclusion.contains("已确认：行数 3"), "{conclusion}");
        let hint = plan.waiting.expect("missing material waits for upload");
        assert_eq!(hint.code, "missing_material");
        assert!(hint.message.contains("缺少"));
        assert!(plan.facts.contains(&"行数：3".to_string()));
    }

    #[test]
    fn cancelled_report_waits_without_retry() {
        let cancelled = report(
            "r_cancel",
            "t_lines",
            "统计行数",
            ReportStatus::Cancelled,
            "已取消",
            &[],
        );
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![task("t_lines", "统计行数", Some(cancelled.clone()))],
            vec![cancelled],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        let conclusion = plan.conclusion.unwrap();
        assert!(conclusion.contains("部分任务未完成"), "{conclusion}");
        assert!(conclusion.contains("统计行数"), "{conclusion}");
        assert_eq!(plan.waiting.unwrap().code, "blocked");
    }

    #[test]
    fn completed_reports_without_numbers_wait_for_clarification() {
        let empty = report(
            "r_empty",
            "t_inspect",
            "检查附件 foo.bin",
            ReportStatus::Completed,
            "检查完成",
            &["mode=inspect", "size=64"],
        );
        let ctx = context(
            vec![other_material("m_foo", "foo.bin", MaterialKind::Binary)],
            vec![task("t_inspect", "检查附件 foo.bin", Some(empty.clone()))],
            vec![empty],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert!(plan.conclusion.unwrap().contains("未包含可汇总的数值结果"));
        assert_eq!(plan.waiting.unwrap().code, "awaiting_user");
    }

    #[test]
    fn no_materials_asks_for_material_or_instructions() {
        let ctx = context(vec![], vec![], vec![], vec![]);
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("目前只有文字目标，没有可分析的附件。请补充材料，或直接说明希望我如何协助。")
        );
        assert!(plan.facts.is_empty());
        assert!(plan.assumptions.is_empty());
        assert!(plan.excluded.is_empty());
        let waiting = plan.waiting.expect("waits for user input");
        assert_eq!(waiting.code, "awaiting_user");
        assert_eq!(waiting.message, "等待补充材料或说明");
    }

    #[test]
    fn non_text_materials_generate_inspect_tasks_up_to_five() {
        let materials: Vec<DecisionMaterial> = (0..7)
            .map(|i| {
                other_material(
                    &format!("m{i}"),
                    &format!("file{i}.bin"),
                    if i % 2 == 0 {
                        MaterialKind::Elf
                    } else {
                        MaterialKind::Archive
                    },
                )
            })
            .collect();
        let ctx = context(materials.clone(), vec![], vec![], vec![]);
        let plan = run_plan(&ctx);
        assert_eq!(plan.tasks.len(), MAX_INSPECT_TASKS);
        for (i, spec) in plan.tasks.iter().enumerate() {
            assert_eq!(spec.kind, TaskKind::Inspect);
            assert_eq!(spec.title, format!("检查附件 file{i}.bin"));
            assert_eq!(spec.input, json!({}));
            assert_eq!(
                spec.requirements,
                vec![MaterialRequirement {
                    name: materials[i].filename.clone(),
                    sha256: Some(materials[i].sha256.clone()),
                }]
            );
        }
        assert!(plan.conclusion.is_none());
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn force_redo_recreates_initial_tasks_and_inherits_state() {
        let mut ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("请重新分析附件", true)],
        );
        ctx.state = FactState {
            facts: vec!["既有事实".to_string()],
            claims: Vec::new(),
            assumptions: vec!["假设 A".to_string()],
            excluded: vec!["排除 B".to_string()],
        };
        let plan = run_plan(&ctx);
        assert_eq!(plan.tasks.len(), 2);
        assert_eq!(plan.tasks[0].title, "统计行数");
        assert_eq!(plan.tasks[1].title, "统计词频");
        assert_eq!(plan.tasks[0].kind, TaskKind::TextAnalysis);
        assert_eq!(plan.facts, vec!["既有事实".to_string()]);
        assert_eq!(plan.assumptions, vec!["假设 A".to_string()]);
        assert_eq!(plan.excluded, vec!["排除 B".to_string()]);
        assert!(plan.conclusion.is_none());
        assert!(plan.waiting.is_none());
    }

    #[test]
    fn force_redo_prefers_latest_version_of_first_text_material() {
        let latest_sha = sha('c');
        let ctx = context(
            vec![
                text_material_version("m_old", "notes.txt", 'a', 1),
                other_material("m_elf", "chall.bin", MaterialKind::Elf),
                text_material_version("m_new", "notes.txt", 'c', 2),
            ],
            demo_tasks(),
            vec![],
            vec![message("请重新分析附件", true)],
        );
        let plan = run_plan(&ctx);
        assert_eq!(plan.tasks.len(), 2);
        for spec in &plan.tasks {
            assert_eq!(spec.input["material_id"], "m_new");
            assert_eq!(spec.input["filename"], "notes.txt");
            assert_eq!(
                spec.requirements[0].sha256.as_deref(),
                Some(latest_sha.as_str())
            );
        }
    }

    #[test]
    fn force_redo_inspect_targets_latest_version_per_filename() {
        let mut old = other_material("m_old", "a.bin", MaterialKind::Elf);
        old.version_no = 1;
        old.sha256 = sha('a');
        let mut new = other_material("m_new", "a.bin", MaterialKind::Elf);
        new.version_no = 2;
        new.sha256 = sha('d');
        let mut other = other_material("m_other", "b.bin", MaterialKind::Archive);
        other.version_no = 1;
        other.sha256 = sha('e');
        let latest_a = sha('d');
        let latest_b = sha('e');
        let ctx = context(
            vec![old, new, other],
            vec![],
            vec![],
            vec![message("redo", true)],
        );
        let plan = run_plan(&ctx);
        assert_eq!(plan.tasks.len(), 2);
        assert_eq!(plan.tasks[0].title, "检查附件 a.bin");
        assert_eq!(
            plan.tasks[0].requirements[0].sha256.as_deref(),
            Some(latest_a.as_str())
        );
        assert_eq!(plan.tasks[1].title, "检查附件 b.bin");
        assert_eq!(
            plan.tasks[1].requirements[0].sha256.as_deref(),
            Some(latest_b.as_str())
        );
    }

    #[test]
    fn redo_phrase_without_force_redo_does_not_create_tasks() {
        let mut ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("请重新分析一下", false)],
        );
        ctx.retry_granted = true;
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。")
        );
    }

    #[test]
    fn force_redo_without_redo_intent_answers_normally() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            vec![],
            vec![message("不同内容的数量是多少？", true)],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(plan.conclusion.as_deref(), Some("不同内容的数量是 2。"));
    }

    #[test]
    fn force_redo_without_materials_reports_missing_materials() {
        let ctx = context(vec![], vec![], vec![], vec![message("请重新分析", true)]);
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(
            plan.conclusion.as_deref(),
            Some("目前只有文字目标，没有可分析的附件。请补充材料，或直接说明希望我如何协助。")
        );
        assert_eq!(plan.waiting.unwrap().code, "awaiting_user");
    }

    #[test]
    fn running_tasks_without_reports_do_not_duplicate_initial_tasks() {
        let mut running = task("t_lines", "统计行数", None);
        running.status = TaskStatus::Running;
        running.current_attempt_id = Some("att_running".to_string());
        let mut freq_running = task("t_freq", "统计词频", None);
        freq_running.status = TaskStatus::Running;
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![running, freq_running],
            vec![],
            vec![],
        );
        let plan = run_plan(&ctx);
        assert_no_tasks(&plan);
        assert_eq!(plan.waiting.unwrap().code, "awaiting_user");
    }

    #[test]
    fn system_known_keys_are_not_treated_as_tokens() {
        let numbers = parse_known_numbers(&[
            "line_count=3".to_string(),
            "token_count=3".to_string(),
            "distinct_tokens=2".to_string(),
            "distinct_lines=2".to_string(),
            "alpha=2".to_string(),
            "beta=1".to_string(),
            "weird=a=b=7".to_string(),
            "size=64".to_string(),
            "mode=token_frequencies".to_string(),
            "note=not-a-number".to_string(),
            "u64ish=18446744073709551615".to_string(),
        ]);
        assert_eq!(numbers.get("line_count"), Some(&3));
        assert_eq!(numbers.get("weird=a=b"), Some(&7));
        assert_eq!(numbers.get("u64ish"), None);
        assert!(!numbers.contains_key("mode"));
        assert!(!numbers.contains_key("note"));
        let knowledge = ReportKnowledge::from_numbers(numbers);
        assert_eq!(knowledge.line_count, Some(3));
        assert_eq!(knowledge.token_count, Some(3));
        assert_eq!(knowledge.distinct_tokens, Some(2));
        assert_eq!(knowledge.distinct_lines, Some(2));
        assert_eq!(knowledge.tokens.get("alpha"), Some(&2));
        assert_eq!(knowledge.tokens.get("beta"), Some(&1));
        assert!(knowledge.tokens.contains_key("weird=a=b"));
        assert!(!knowledge.tokens.contains_key("line_count"));
        assert!(!knowledge.tokens.contains_key("token_count"));
        assert!(!knowledge.tokens.contains_key("size"));
    }

    #[test]
    fn planner_from_config_mock_returns_mock_planner() {
        let mut cfg = WorkflowConfig {
            mode: PlannerMode::Mock,
            mock_cost_per_call_usd: 0.02,
            ..WorkflowConfig::default()
        };
        cfg.base_url = Some("http://127.0.0.1:9".to_string());
        cfg.model = Some("ignored".to_string());
        let planner = planner_from_config(&cfg);
        assert_eq!(planner.mode(), PlannerMode::Mock);
        assert_eq!(planner.name(), "mock");
        let empty = context(vec![], vec![], vec![], vec![]);
        let result = block_on(planner.decide(&empty)).unwrap();
        assert_eq!(result.usage.cost_usd, 0.02);
        assert_eq!(result.usage.calls, 1);
    }

    #[test]
    fn token_matching_respects_boundaries() {
        let mut tokens = BTreeMap::new();
        tokens.insert("alpha".to_string(), 2);
        tokens.insert("beta".to_string(), 1);
        assert_eq!(mentioned_tokens("alpha 出现几次", &tokens).len(), 1);
        assert!(mentioned_tokens("alphabet 是什么", &tokens).is_empty());
        assert_eq!(mentioned_tokens("请总结 alpha 和 beta", &tokens).len(), 2);
        assert_eq!(mentioned_tokens("ALPHA 出现几次", &tokens).len(), 1);
        assert!(mentions_token("alpha出现", "alpha"));
    }

    #[test]
    fn run_without_any_report_or_message_uses_awaiting_state() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            vec![],
            vec![],
            vec![],
        );
        let result = run(&ctx);
        assert_eq!(result.output.tasks.len(), 2);
        // Sanity check that a fresh context without materials is a distinct
        // branch and never falls through to task creation.
        let empty = context(vec![], vec![], vec![], vec![]);
        assert_no_tasks(&run_plan(&empty));
    }

    #[test]
    fn plan_is_json_serializable() {
        let ctx = context(
            vec![text_material("m1", "notes.txt")],
            demo_tasks(),
            demo_reports(),
            vec![],
        );
        let plan = run_plan(&ctx);
        let value = serde_json::to_value(&plan).unwrap();
        assert_eq!(
            value["conclusion"],
            Value::String(
                "已确认：行数 3；alpha 出现 2 次；beta 出现 1 次；不同内容 2 种。".to_string()
            )
        );
        assert!(value["tasks"].as_array().unwrap().is_empty());
    }
}
