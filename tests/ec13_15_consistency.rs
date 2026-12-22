//! EC-13..EC-15 acceptance tests: contradictory reports, shared sources and
//! duplicate task suppression / explicit retry.
//!
//! All scenarios are offline and deterministic:
//! * EC-13 uses gated shell tasks plus a gated planner round to force a known
//!   arrival order instead of racing the scheduler.
//! * EC-14 drives the real fingerprint (local KB), search (SearXNG against a
//!   loopback mock) and dialogue (OpenAI-compatible mock with separate
//!   organizer / reasoning models) modules and inspects `state.sources`.
//! * EC-15 gates the first attempt so the exact planner call count before and
//!   after the duplicate proposal can be observed, then asks for an explicit
//!   retry through `POST /messages` with `grant_retry=true`.

mod common;

use baton::config::{DialogueConfig, SearchConfig, SearchProvider};
use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

// ---------------------------------------------------------------------------
// EC-13: contradictory reports are kept side by side, pending human review
// ---------------------------------------------------------------------------

/// EC-13: two valid shell reports print contradictory `answer=left` /
/// `answer=right` claims. Arrival order is forced deterministically:
/// the left report is processed first (and becomes a planner fact), then the
/// right report arrives. Both reports, their evidence/material versions and
/// both facts/conclusions must remain; the conflict is marked pending and is
/// never resolved by arrival order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec13_contradictory_reports_are_kept_pending_side_by_side() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();

    let left_spec = gate.gated_spec_req(
        "左侧计数器",
        "left",
        "printf 'answer=left\\n'",
        vec![req("sample.txt")],
    );
    let right_spec = gate.gated_spec_req(
        "右侧计数器",
        "right",
        "printf 'answer=right\\n'",
        vec![req("sample.txt")],
    );
    // Round 1: create both shell tasks.
    planner.push_plan(plan_with_tasks(vec![left_spec, right_spec]));
    // Round 2 (only the left report has arrived): gated so the test can
    // observe that the right report is genuinely not part of this round.
    planner.push_gated_plan(plan_tasks_conclusion(
        Vec::new(),
        "左侧报告先到：结论为 answer=left，等待右侧对照。",
        &["左侧报告结论：answer=left"],
    ));
    // Round 3 (the right report arrives): keep the earlier fact and add the
    // contradicting one, marking the conflict as waiting for a human.
    planner.set_default_plan(plan_tasks_conclusion(
        Vec::new(),
        "两份报告结论相反，answer 冲突待人工确认。",
        &["右侧报告结论：answer=right"],
    ));

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.shell_timeout_secs = 30;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("判断计数器输出 answer 是 left 还是 right")
                .title("EC-13 冲突报告")
                .text("sample.txt", "left\nright\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    gate.wait_ready("left", Duration::from_secs(20)).await;
    gate.wait_ready("right", Duration::from_secs(20)).await;
    let running = app
        .wait_state(
            &pid,
            "两个 shell 任务运行中",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st
                        .tasks
                        .iter()
                        .all(|t| t.status == TaskStatus::Running && t.attempts.len() == 1)
            },
        )
        .await;
    let material_id = running.materials[0].id.clone();
    assert_eq!(running.materials.len(), 1, "两个任务应绑定同一份材料");

    // Let the left report arrive first.
    gate.release("left");
    planner.wait_entered(1).await;
    {
        let contexts = planner.contexts();
        assert_eq!(contexts.len(), 2, "首轮 + 左侧报告轮，不应有额外模型调用");
        assert_eq!(contexts[1].planning_reason, "new_reports");
        assert_eq!(
            contexts[1].new_reports.len(),
            1,
            "第二轮只应看到先到达的左侧报告"
        );
        assert!(
            contexts[1].new_reports[0]
                .known
                .iter()
                .any(|k| k.contains("answer=left")),
            "第二轮报告应为左侧输出：{:?}",
            contexts[1].new_reports[0].known
        );
    }
    let mid = app.get_state(&pid).await;
    assert_eq!(mid.reports.len(), 1, "右侧门控未放行，只能有一份报告");
    assert!(
        mid.reports[0]
            .known
            .iter()
            .any(|k| k.contains("answer=left")),
        "先到达的报告应为左侧：{:?}",
        mid.reports[0].known
    );
    assert!(
        mid.conflicts.is_empty(),
        "只有一份报告时不得产生冲突：{:?}",
        mid.conflicts
    );
    let left_report_id = mid.reports[0].id.clone();

    // Let the gated second round commit the left fact, then release the right
    // task so its contradicting report arrives in a later round.
    planner.release_one();
    let after_left = app
        .wait_state(
            &pid,
            "左侧报告的事实已提交",
            Duration::from_secs(20),
            |st| {
                st.state.claims.iter().any(|f| f.contains("answer=left"))
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    assert!(
        after_left.conflicts.is_empty(),
        "右侧尚未完成时不得产生冲突"
    );
    assert_eq!(
        task_by_title(&after_left, "右侧计数器").status,
        TaskStatus::Running,
        "右侧任务应仍在门控中运行"
    );

    gate.release("right");
    let settled = app
        .wait_state(
            &pid,
            "冲突待确认且两份报告均被处理",
            Duration::from_secs(20),
            |st| {
                st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.conflicts.len() == 1
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    quiet_ms(400).await;
    let st = app.get_state(&pid).await;

    // --- Tasks, attempts and reports: neither side overwrote the other. ---
    assert_eq!(st.tasks.len(), 2);
    assert_eq!(st.tasks[0].id, settled.tasks[0].id, "任务集合应保持稳定");
    let left_task = task_by_title(&st, "左侧计数器").clone();
    let right_task = task_by_title(&st, "右侧计数器").clone();
    assert_eq!(left_task.status, TaskStatus::Completed);
    assert_eq!(right_task.status, TaskStatus::Completed);
    assert_eq!(left_task.attempt_count, 1);
    assert_eq!(right_task.attempt_count, 1);

    assert_eq!(st.reports.len(), 2, "两份报告都必须保留，不能被覆盖");
    let left_report = st
        .reports
        .iter()
        .find(|r| r.id == left_report_id)
        .unwrap_or_else(|| panic!("先到达的左侧报告丢失：{:?}", st.reports))
        .clone();
    let right_report = st
        .reports
        .iter()
        .find(|r| r.id != left_report_id)
        .expect("右侧报告必须存在")
        .clone();
    assert_ne!(left_report.id, right_report.id);
    assert_eq!(left_report.status, ReportStatus::Completed);
    assert_eq!(right_report.status, ReportStatus::Completed);
    assert!(!left_report.late && !right_report.late);
    assert!(
        left_report.known.iter().any(|k| k.contains("answer=left")),
        "左侧报告原标题应保留：{:?}",
        left_report.known
    );
    assert!(
        right_report
            .known
            .iter()
            .any(|k| k.contains("answer=right")),
        "右侧报告原标题应保留：{:?}",
        right_report.known
    );
    // Arrival order: the left report was captured by round 2, the right by
    // round 3. This proves the two reports were not merged/overwritten.
    assert_eq!(
        left_report.processed_round,
        Some(2),
        "左侧报告应在第 2 轮被处理"
    );
    assert_eq!(
        right_report.processed_round,
        Some(3),
        "右侧报告应在第 3 轮被处理"
    );

    // --- Conflict view: pending, both sides, full evidence & versions. ---
    assert_eq!(
        st.conflicts.len(),
        1,
        "应恰好有一个冲突：{:?}",
        st.conflicts
    );
    let conflict = &st.conflicts[0];
    assert_eq!(conflict.key, "answer");
    assert_eq!(
        conflict.status, "pending",
        "冲突必须等待人工确认，不能自动裁决"
    );
    assert!(
        conflict.message.contains("人工确认"),
        "冲突说明应提示人工确认：{}",
        conflict.message
    );
    assert_eq!(conflict.sides.len(), 2, "冲突应同时呈现双方依据");
    let mut by_value: HashMap<&str, &ConflictSide> = HashMap::new();
    for side in &conflict.sides {
        by_value.insert(side.value.as_str(), side);
    }
    assert!(
        by_value.contains_key("left"),
        "缺少 left 一侧：{:?}",
        conflict.sides
    );
    assert!(
        by_value.contains_key("right"),
        "缺少 right 一侧：{:?}",
        conflict.sides
    );

    for (value, expected_report, expected_task) in [
        ("left", &left_report, &left_task),
        ("right", &right_report, &right_task),
    ] {
        let side = by_value[value];
        assert_eq!(side.report_id, expected_report.id);
        assert_eq!(side.task_id, expected_task.id);
        assert_eq!(
            side.task_title.as_deref(),
            Some(expected_task.title.as_str())
        );
        assert_eq!(side.attempt_id, expected_report.attempt_id);
        assert_eq!(
            side.summary, expected_report.summary,
            "{value} 一侧的摘要应与原报告一致"
        );
        assert_eq!(
            side.evidence, expected_report.known,
            "{value} 一侧应保留原报告的全部 known 依据"
        );
        assert!(
            side.evidence
                .iter()
                .any(|e| e.contains(&format!("answer={value}"))),
            "{value} 一侧的依据应包含对应原文：{:?}",
            side.evidence
        );

        // Applicable material versions must match the attempt that produced
        // the report, and both tasks were pinned to the uploaded material.
        let attempt = expected_task
            .attempts
            .iter()
            .find(|a| a.id == side.attempt_id)
            .unwrap_or_else(|| panic!("{value} 侧 attempt 不存在"));
        assert_eq!(
            side.material_versions, attempt.material_versions,
            "{value} 一侧的材料版本应与 attempt.material_versions 一致"
        );
        assert_eq!(side.material_versions, vec![material_id.clone()]);
        assert_eq!(attempt.material_versions, vec![material_id.clone()]);
        assert!(attempt.report_id.as_deref() == Some(expected_report.id.as_str()));
    }

    // --- Facts/conclusions: the later arrival did not wipe the earlier one. ---
    assert_eq!(
        st.state.claims,
        vec![
            "左侧报告结论：answer=left".to_string(),
            "右侧报告结论：answer=right".to_string(),
        ],
        "两轮事实应同时保留，不能被后到报告覆盖"
    );
    let conclusion_contents: Vec<&str> =
        st.conclusions.iter().map(|c| c.content.as_str()).collect();
    assert!(
        conclusion_contents
            .iter()
            .any(|c| c.contains("左侧报告先到")),
        "第 2 轮结论应保留：{conclusion_contents:?}"
    );
    assert!(
        conclusion_contents
            .iter()
            .any(|c| c.contains("冲突待人工确认")),
        "第 3 轮结论应记录冲突：{conclusion_contents:?}"
    );
    assert_eq!(
        st.conclusions.len(),
        2,
        "两轮结论都保留，不应互相覆盖：{conclusion_contents:?}"
    );

    // Planner saw the left fact when deciding round 3.
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 3, "恰好三轮决策：首轮 + 左侧 + 右侧");
    assert_eq!(contexts[2].planning_reason, "new_reports");
    assert!(
        contexts[2]
            .new_reports
            .iter()
            .any(|r| r.known.iter().any(|k| k.contains("answer=right"))),
        "第 3 轮应收到右侧报告"
    );
    assert!(
        contexts[2]
            .state
            .claims
            .iter()
            .any(|f| f.contains("answer=left")),
        "第 3 轮上下文应能看到上一轮保留的左侧事实"
    );

    // The reports are also traceable through the event log.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 2);
    assert_eq!(event_count(&events, "round_committed"), 3);
    assert_eq!(event_count(&events, "task_suppressed"), 0);
    assert_eq!(event_count(&events, "task_retried"), 0);

    app.shutdown().await;
}

/// EC-13 counterexample: two text-analysis reports with the same structured
/// value (`line_count=3`) must NOT be flagged as a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec13_same_text_analysis_claim_does_not_conflict() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![
        text_spec("统计 A 文件行数", "lines", "a.txt", vec![req("a.txt")]),
        text_spec("统计 B 文件行数", "lines", "b.txt", vec![req("b.txt")]),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("对照：两份文本行数相同")
                .title("EC-13 同值不冲突")
                .text("a.txt", "one\ntwo\n")
                .text("b.txt", "three\nfour\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let _ = app
        .wait_state(
            &pid,
            "两个文本分析完成且无冲突",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    quiet_ms(300).await;
    let st = app.get_state(&pid).await;

    assert_eq!(st.tasks.len(), 2, "两份不同文件的分析任务不应被去重");
    assert_eq!(st.reports.len(), 2);
    for report in &st.reports {
        assert_eq!(report.status, ReportStatus::Completed);
        assert_eq!(
            report.known,
            vec!["line_count=2".to_string()],
            "两份报告应给出一致的 line_count=2"
        );
    }
    assert!(
        st.conflicts.is_empty(),
        "相同 key=value 取值不能被标记为冲突：{:?}",
        st.conflicts
    );

    app.shutdown().await;
}

// ---------------------------------------------------------------------------
// EC-14: fingerprint + search + dialogue citing the same URL -> shared source
// ---------------------------------------------------------------------------

const KB_SOURCE_URL: &str = "https://ctf-wiki.org/misc/encode/computer/";
const KB_CANONICAL_KEY: &str = "url:https://ctf-wiki.org/misc/encode/computer";
const SEARCH_MARKER: &str = "SEARCH_SUMMARY_ONLY_EC14";
const DIALOGUE_MARKER: &str = "DIALOGUE_SUGGESTION_ONLY_EC14";
const PLANNER_FACT: &str = "planner 事实：样例文本含 base64/hex/编码/词频/行数关键词";

/// EC-14: the real fingerprint (local KB), two search tasks and one dialogue
/// task all cite the KB source URL. `state.sources` must merge them into one
/// shared source whose independent evidence count is the number of distinct
/// module kinds (not the number of retellings), and the dialogue suggestion /
/// search summary must never be auto-promoted into `state.claims`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec14_fingerprint_search_and_dialogue_share_one_source() {
    let mock = MockHttp::start(|req| {
        if req.path == "/search" {
            // SearXNG JSON adapter response: the same URL the local KB cites.
            MockReply::ok_json(
                json!({
                    "results": [{
                        "url": KB_SOURCE_URL,
                        "title": "文本与编码分析（SearXNG mock）",
                        "content": format!("识别 Base64、Hex 与文本统计 {SEARCH_MARKER}")
                    }]
                })
                .to_string(),
            )
        } else if req.path == "/chat/completions" {
            let body = req.body_json();
            let model = body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if model == "small-ctx" {
                // Organizer step: free-form background summary.
                MockReply::chat_completion(
                    "背景整理：样例文本涉及 base64、hex、编码、词频与行数，属于编码与文本分析类题目。",
                )
            } else if model == "reason-llm" {
                // Reasoning step: strict JSON with suggestions + URL evidence.
                let content = json!({
                    "summary": "建议先做编码识别与文本统计。",
                    "suggestions": [{
                        "text": format!("按 Base64、Hex、词频、行数的顺序验证样例文本 {DIALOGUE_MARKER}"),
                        "rationale": format!("参考 {KB_SOURCE_URL} 的编码分析思路。"),
                        "evidence_refs": ["sample.txt"]
                    }]
                })
                .to_string();
                MockReply::chat_completion(&content)
            } else {
                MockReply::json(400, format!("unexpected dialogue model: {model}"))
            }
        } else {
            MockReply::json(404, format!("unexpected mock path: {}", req.path))
        }
    })
    .await;
    let mock_base = mock.base.clone();

    let planner = ScriptedPlanner::new();
    planner.push_plan(PlanOutput {
        state_updates: None,
        facts: vec![PLANNER_FACT.to_string()],
        assumptions: Vec::new(),
        excluded: Vec::new(),
        tasks: vec![
            // Fingerprint: no requirements -> all materials; local KB matches
            // the "base64/hex/词频/行数" keywords and cites KB_SOURCE_URL.
            fingerprint_spec("本地知识库指纹匹配"),
            // Two distinct search tasks (different queries -> different dedupe
            // keys) that both return the same URL: a repeated retelling that
            // must not inflate the independent evidence count.
            search_spec("搜索编码与词频资料", "base64 hex 编码 词频 行数"),
            search_spec("搜索文本统计资料", "base64 文本 统计 行数"),
            // Dialogue: organizer + reasoning mock, both reachable over HTTP.
            dialogue_spec(
                "咨询编码分析建议",
                "如何分析含 base64 与 hex 关键词的样例文本？",
            ),
        ],
        conclusion: None,
        waiting: None,
    });

    let app = TestApp::with_scripted(planner.clone(), move |cfg| {
        cfg.search = SearchConfig {
            provider: Some(SearchProvider::Searxng),
            base_url: Some(mock_base.clone()),
            api_key: None,
            timeout_secs: 10,
            max_results: 5,
            ..SearchConfig::default()
        };
        cfg.dialogue = DialogueConfig {
            base_url: Some(mock_base.clone()),
            api_key: None,
            small_model: Some("small-ctx".to_string()),
            reasoning_model: Some("reason-llm".to_string()),
            timeout_secs: 10,
        };
    })
    .await;

    let created = app
        .create(
            CreateReq::new("分析包含 base64 hex 编码 词频 行数的样例文本")
                .title("EC-14 共同出处")
                .text(
                    "sample.txt",
                    "base64 hex 编码 词频 行数 文本分析 字符统计\nsample EC-14\n",
                )
                .allow_external(true),
        )
        .await;
    let pid = created.problem_id.clone();
    let material_id = created.state.materials[0].id.clone();

    let _ = app
        .wait_state(
            &pid,
            "指纹/搜索/对话完成并汇总共同出处",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 4
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 4
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .sources
                        .iter()
                        .any(|s| s.url.as_deref() == Some(KB_SOURCE_URL))
            },
        )
        .await;
    quiet_ms(300).await;
    let st = app.get_state(&pid).await;

    // --- All four tasks ran through the real modules and completed. ---
    assert_eq!(st.tasks.len(), 4);
    assert_eq!(
        st.tasks
            .iter()
            .filter(|t| t.kind == TaskKind::Fingerprint)
            .count(),
        1
    );
    assert_eq!(
        st.tasks
            .iter()
            .filter(|t| t.kind == TaskKind::Search)
            .count(),
        2
    );
    assert_eq!(
        st.tasks
            .iter()
            .filter(|t| t.kind == TaskKind::Dialogue)
            .count(),
        1
    );
    assert!(st.tasks.iter().all(|t| t.status == TaskStatus::Completed));
    assert_eq!(st.reports.len(), 4);
    assert!(st
        .reports
        .iter()
        .all(|r| r.status == ReportStatus::Completed));

    // Fingerprint actually produced a KB candidate bound to the material and
    // citing the KB source URL.
    assert!(
        !st.fingerprints.is_empty(),
        "指纹任务应写入 fingerprints 记录"
    );
    assert!(
        st.fingerprints.iter().any(|fp| {
            fp.material_id.as_deref() == Some(material_id.as_str())
                && fp
                    .candidates
                    .iter()
                    .any(|c| c.source == KB_SOURCE_URL && c.kb_id == "misc-text-encoding")
        }),
        "本地知识库应命中 misc-text-encoding 并引用 KB 来源：{:?}",
        st.fingerprints
    );

    // Every module's report kept the shared URL; dialogue/search report text
    // is present in reports but must not leak into facts.
    assert!(
        st.reports.iter().any(|r| {
            r.task_id == task_kind_id(&st, TaskKind::Dialogue)
                && r.known.iter().any(|k| k.contains(KB_SOURCE_URL))
                && r.known.iter().any(|k| k.contains(DIALOGUE_MARKER))
        }),
        "对话报告应保留建议、依据与来源 URL：{:?}",
        st.reports
    );
    assert!(
        st.reports.iter().any(|r| {
            r.task_id == task_kind_id(&st, TaskKind::Search)
                && r.known.iter().any(|k| k.contains(KB_SOURCE_URL))
                && r.known.iter().any(|k| k.contains(SEARCH_MARKER))
        }),
        "搜索报告应保留摘要与来源 URL：{:?}",
        st.reports
    );
    assert!(
        st.reports.iter().any(|r| {
            r.task_id == task_kind_id(&st, TaskKind::Fingerprint)
                && r.known.iter().any(|k| k.contains(KB_SOURCE_URL))
        }),
        "指纹报告应保留来源 URL：{:?}",
        st.reports
    );

    // --- state.sources: one shared source, counted by distinct module kinds. ---
    let matching: Vec<&SourceReference> = st
        .sources
        .iter()
        .filter(|s| s.url.as_deref() == Some(KB_SOURCE_URL))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "同一 URL 应合并为一个共同出处条目：{:?}",
        st.sources
    );
    let source = matching[0];
    assert_eq!(source.key, KB_CANONICAL_KEY, "来源 key 应按规范 URL 合并");
    assert!(
        source.shared,
        "指纹 + 搜索 + 对话共同引用应标记 shared=true"
    );
    assert_eq!(
        source.kinds,
        vec![
            "dialogue".to_string(),
            "fingerprint".to_string(),
            "search".to_string()
        ],
        "kinds 应只包含去重后的模块种类"
    );
    assert_eq!(
        source.independent_evidence_count,
        source.kinds.len(),
        "独立证据数应按去重后的模块种类计数"
    );
    assert_eq!(source.independent_evidence_count, 3);
    assert!(
        source.origins.len() > source.kinds.len(),
        "同一来源可有多条 origin（指纹表/报告、两个搜索任务），但不得重复计入独立证据：origins={:?}",
        source.origins
    );
    let count_kind = |kind: &str| source.origins.iter().filter(|o| o.kind == kind).count();
    assert!(
        count_kind("fingerprint") >= 2,
        "指纹候选记录与指纹报告都应保留为 origin：{:?}",
        source.origins
    );
    assert_eq!(
        count_kind("search"),
        2,
        "两个搜索任务转述同一 URL 应保留两条 origin，但不增加独立证据数：{:?}",
        source.origins
    );
    assert_eq!(
        count_kind("dialogue"),
        1,
        "对话报告应作为 dialogue origin：{:?}",
        source.origins
    );
    // Every origin must be non-empty and mention the source at least once.
    for origin in &source.origins {
        assert!(origin.mentions >= 1);
        assert!(!origin.ref_id.is_empty());
    }
    assert!(
        source
            .title
            .as_deref()
            .map(|t| t.contains("文本与编码"))
            .unwrap_or(false),
        "来源标题应来自 KB 候选：{:?}",
        source.title
    );

    // --- Facts only come from the planner; suggestions/summaries do not. ---
    assert_eq!(
        st.state.claims,
        vec![PLANNER_FACT.to_string()],
        "facts 只能包含 planner 返回的事实，不能因对话/搜索自动新增"
    );
    assert!(
        !st.state.claims.iter().any(|f| f.contains(DIALOGUE_MARKER)),
        "对话建议不得自动升级为事实：{:?}",
        st.state.claims
    );
    assert!(
        !st.state.claims.iter().any(|f| f.contains(SEARCH_MARKER)),
        "搜索摘要不得自动升级为事实：{:?}",
        st.state.claims
    );
    assert!(
        st.state.assumptions.is_empty(),
        "对话/搜索不得写入 assumptions：{:?}",
        st.state.assumptions
    );
    assert!(st.conflicts.is_empty(), "本场景不存在结构化结论冲突");

    // --- The external services were really called by the modules. ---
    let requests = mock.requests();
    let search_reqs: Vec<_> = requests.iter().filter(|r| r.path == "/search").collect();
    assert_eq!(search_reqs.len(), 2, "两个搜索任务应各自请求 SearXNG mock");
    assert!(
        search_reqs.iter().all(|r| r.query.contains("format=json")),
        "SearXNG 请求应携带 format=json：{:?}",
        search_reqs.iter().map(|r| &r.query).collect::<Vec<_>>()
    );
    let chat_reqs: Vec<_> = requests
        .iter()
        .filter(|r| r.path == "/chat/completions")
        .collect();
    assert_eq!(chat_reqs.len(), 2, "对话任务应依次调用整理模型与推理模型");
    let models: Vec<String> = chat_reqs
        .iter()
        .filter_map(|r| {
            r.body_json()
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert!(
        models.iter().any(|m| m == "small-ctx"),
        "应调用 small_model，实际模型：{models:?}"
    );
    assert!(
        models.iter().any(|m| m == "reason-llm"),
        "应调用 reasoning_model，实际模型：{models:?}"
    );

    app.shutdown().await;
}

/// Task id of the first task with the given kind (helper for EC-14).
fn task_kind_id(st: &ProblemState, kind: TaskKind) -> String {
    st.tasks
        .iter()
        .find(|t| t.kind == kind)
        .unwrap_or_else(|| panic!("找不到类型为 {kind:?} 的任务"))
        .id
        .clone()
}

// ---------------------------------------------------------------------------
// EC-15: duplicate proposal is suppressed; explicit retry keeps old records
// ---------------------------------------------------------------------------

/// EC-15: the planner proposes the exact same shell task in round 2 without
/// new evidence. The task must not be re-dispatched: no new attempt, no new
/// report, `suppressed_count` increments, a `task_suppressed` event carries the
/// latest report id/status, and the old report remains visible. Then the user
/// explicitly retries with `grant_retry=true`: the old attempt/report are kept
/// and a new attempt (`attempt_no+1`) and report are added instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec15_duplicate_task_is_suppressed_and_explicit_retry_keeps_old_attempt() {
    let gate = Gate::new();
    let planner = ScriptedPlanner::new();

    // Identical spec on all three rounds (title/kind/input/requirements all
    // equal -> identical dedupe key). The gate lets the test observe the
    // planner call count before the first report and after the duplicate
    // proposal; on the retry attempt the release file already exists, so the
    // command finishes immediately.
    let spec = gate.gated_spec_req(
        "重复任务：输出计数器",
        "dup",
        "printf 'answer=42\\n'",
        vec![req("sample.txt")],
    );
    // Round 1: create the task.
    planner.push_plan(plan_with_tasks(vec![spec.clone()]));
    // Round 2: propose the identical spec again without any new evidence.
    planner.push_plan(plan_with_tasks(vec![spec.clone()]));
    // Round 3: propose it again after the user grants an explicit retry.
    planner.push_plan(plan_with_tasks(vec![spec.clone()]));

    // Round 4 (new report after the retry) uses the default empty plan.

    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.shell_timeout_secs = 30;
    })
    .await;
    let created = app
        .create(
            CreateReq::new("输出计数器结果")
                .title("EC-15 重复任务")
                .text("sample.txt", "alpha\nbeta\nalpha\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    // First attempt is running behind the gate: exactly one planner round so
    // far and no report yet.
    gate.wait_ready("dup", Duration::from_secs(20)).await;
    let before_report = app.get_state(&pid).await;
    assert_eq!(before_report.tasks.len(), 1);
    assert_eq!(before_report.tasks[0].status, TaskStatus::Running);
    assert_eq!(before_report.tasks[0].attempt_count, 1);
    assert!(before_report.reports.is_empty());
    assert_eq!(planner.calls(), 1, "首轮仅一次 planner 调用");
    assert_eq!(before_report.runs.len(), 1);
    assert_eq!(
        task_by_title(&before_report, "重复任务：输出计数器").id,
        before_report.tasks[0].id
    );

    // Release the first attempt. Its report triggers round 2, where the
    // planner repeats the exact same spec.
    gate.release("dup");
    let suppressed = app
        .wait_state(
            &pid,
            "重复任务被抑制且等待用户",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.tasks[0].attempt_count == 1
                    && st.tasks[0].suppressed_count == 1
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    quiet_ms(400).await;
    let st1 = app.get_state(&pid).await;

    // --- Suppression: no new task / attempt / report, only one extra round. ---
    assert_eq!(st1.tasks.len(), 1, "重复提议不得新建任务");
    let task1 = &st1.tasks[0];
    assert_eq!(task1.title, "重复任务：输出计数器");
    assert_eq!(task1.kind, TaskKind::Shell);
    assert_eq!(task1.status, TaskStatus::Completed);
    assert_eq!(task1.attempt_count, 1, "无新依据时不得新增 attempt");
    assert_eq!(task1.attempts.len(), 1);
    assert_eq!(
        task1.suppressed_count, 1,
        "重复提议应记录 suppressed_count=1"
    );
    assert!(task1.last_suppressed_at.is_some());
    assert_eq!(suppressed.tasks[0].suppressed_count, 1);

    assert_eq!(st1.reports.len(), 1, "重复提议不得新增报告");
    let old_attempt = task1.attempts[0].clone();
    let old_report = st1.reports[0].clone();
    assert_eq!(old_attempt.attempt_no, 1);
    assert_eq!(old_attempt.status, AttemptStatus::Completed);
    assert_eq!(old_report.status, ReportStatus::Completed);
    assert_eq!(old_report.attempt_id, old_attempt.id);
    assert_eq!(
        old_report.processed_round,
        Some(2),
        "旧报告应被第 2 轮的重复提议处理，而非被覆盖"
    );
    assert!(
        old_report.known.iter().any(|k| k.contains("answer=42")),
        "旧报告内容应保留：{:?}",
        old_report.known
    );
    assert_eq!(
        task1.latest_report.as_ref().map(|r| r.id.clone()),
        Some(old_report.id.clone()),
        "任务视图仍应展示已尝试的结果"
    );
    // The user-visible result of the suppressed round explains what happened.
    assert!(
        st1.conclusions
            .iter()
            .any(|c| c.content.contains("已合并") && c.content.contains("未重复派发")),
        "重复提议应生成可读说明，指向既有结果：{:?}",
        st1.conclusions
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );

    // "planner 轮次仅增加一次": before the first report there was 1 round; the
    // duplicate proposal consumed exactly one more round and then settled.
    assert_eq!(planner.calls(), 2, "重复提议只应触发一次额外 planner 轮次");
    assert_eq!(st1.runs.len(), 2, "应只有首轮与重复提议两轮决策");
    assert_eq!(st1.runs[0].round_no, 1);
    assert_eq!(st1.runs[1].round_no, 2);
    assert_eq!(st1.runs[0].status, "committed");
    assert_eq!(st1.runs[1].status, "committed");
    assert_eq!(st1.usage.workflow_calls, 2);

    let events1 = app.all_events(&pid).await;
    assert_eq!(event_count(&events1, "task_created"), 1, "不得再次创建任务");
    assert_eq!(event_count(&events1, "task_started"), 1, "不得再次启动任务");
    assert_eq!(event_count(&events1, "task_suppressed"), 1);
    assert_eq!(event_count(&events1, "task_retried"), 0);
    assert_eq!(event_count(&events1, "round_committed"), 2);
    let suppressed_events = events_of_kind(&events1, "task_suppressed");
    let payload = &suppressed_events[0].payload;
    assert_eq!(
        payload.get("task_id").and_then(Value::as_str),
        Some(task1.id.as_str())
    );
    assert_eq!(
        payload.get("title").and_then(Value::as_str),
        Some("重复任务：输出计数器")
    );
    assert_eq!(
        payload.get("reason").and_then(Value::as_str),
        Some("duplicate_without_new_evidence"),
        "无新依据的重复提议应使用稳定原因"
    );
    assert_eq!(
        payload.get("suppressed_count").and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        payload.get("latest_report_id").and_then(Value::as_str),
        Some(old_report.id.as_str()),
        "task_suppressed 应指出旧报告，便于展示已尝试内容"
    );
    assert_eq!(
        payload.get("latest_report_status").and_then(Value::as_str),
        Some("completed")
    );

    // Round 2's planner context shows the prior attempt/result, and no retry
    // was granted yet.
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 2);
    assert_eq!(contexts[1].planning_reason, "new_reports");
    assert!(!contexts[1].retry_granted);
    assert_eq!(contexts[1].new_reports.len(), 1);
    assert_eq!(contexts[1].new_reports[0].id, old_report.id);
    assert_eq!(contexts[1].tasks.len(), 1);
    assert_eq!(contexts[1].tasks[0].id, task1.id);
    assert_eq!(
        contexts[1].tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.clone()),
        Some(old_report.id.clone()),
        "重复提议时 planner 应能看到上次尝试的结果"
    );

    // --- Explicit retry: keep old attempt/report, add attempt_no+1. ---
    let retry_message = "明确重试：请重新运行输出计数器的任务。";
    let _ = app.message(&pid, retry_message, false, true).await;
    let _retried = app
        .wait_state(
            &pid,
            "明确重试后新增 attempt 且旧记录保留",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].attempt_count == 2
                    && st.tasks[0].attempts.len() == 2
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    quiet_ms(400).await;
    let st2 = app.get_state(&pid).await;

    // Still one task (retry does not create a new task), now with two attempts.
    assert_eq!(st2.tasks.len(), 1, "明确重试不得新建任务");
    let task2 = &st2.tasks[0];
    assert_eq!(task2.id, task1.id, "重试应沿用同一 task_id");
    assert_eq!(task2.status, TaskStatus::Completed);
    assert_eq!(task2.attempt_count, 2, "明确重试应新增 attempt");
    assert_eq!(task2.attempts.len(), 2);
    assert_eq!(task2.attempts[0].attempt_no, 1);
    assert_eq!(task2.attempts[1].attempt_no, 2);
    assert_eq!(task2.attempts[0].id, old_attempt.id, "旧 attempt 必须保留");
    assert_eq!(task2.attempts[0].status, AttemptStatus::Completed);
    assert!(!task2.attempts[0].is_current);
    let new_attempt = task2.attempts[1].clone();
    assert_ne!(new_attempt.id, old_attempt.id);
    assert_eq!(new_attempt.attempt_no, 2);
    assert_eq!(new_attempt.status, AttemptStatus::Completed);
    assert!(new_attempt.is_current);
    assert_eq!(
        task2.current_attempt_id.as_deref(),
        Some(new_attempt.id.as_str())
    );
    // Version binding is preserved on both attempts.
    let material_id = st2.materials[0].id.clone();
    assert_eq!(st2.materials.len(), 1);
    assert_eq!(old_attempt.material_versions, vec![material_id.clone()]);
    assert_eq!(new_attempt.material_versions, vec![material_id.clone()]);

    // Old report untouched; new report added and linked to the new attempt.
    assert_eq!(st2.reports.len(), 2, "新报告应追加，而不是覆盖旧报告");
    let old_now = report_by_attempt(&st2, &old_attempt.id)
        .unwrap_or_else(|| panic!("旧 attempt 的报告丢失：{:?}", st2.reports))
        .clone();
    assert_eq!(old_now.id, old_report.id, "旧报告 id 不应变化");
    assert_eq!(old_now.attempt_id, old_attempt.id);
    assert_eq!(old_now.status, ReportStatus::Completed);
    assert_eq!(old_now.summary, old_report.summary);
    assert_eq!(old_now.known, old_report.known);
    assert_eq!(old_now.created_at, old_report.created_at);
    assert_eq!(
        old_now.processed_round,
        Some(2),
        "旧报告的轮次引用不应被重试改写"
    );

    let new_report = report_by_attempt(&st2, &new_attempt.id)
        .unwrap_or_else(|| panic!("新 attempt 应产出新报告：{:?}", st2.reports))
        .clone();
    assert_ne!(new_report.id, old_report.id, "新运行应生成新的报告编号");
    assert_eq!(new_report.task_id, task2.id);
    assert_eq!(new_report.status, ReportStatus::Completed);
    assert!(new_report.known.iter().any(|k| k.contains("answer=42")));
    assert_eq!(
        new_report.processed_round,
        Some(4),
        "新报告应由重试后的下一轮处理"
    );
    assert_eq!(
        task2.latest_report.as_ref().map(|r| r.id.clone()),
        Some(new_report.id.clone()),
        "任务视图应指向新运行的结果"
    );
    assert_eq!(
        task2.attempts[0].report_id.as_deref(),
        Some(old_report.id.as_str()),
        "旧 attempt 仍应能追溯到旧报告"
    );
    assert_eq!(
        task2.attempts[1].report_id.as_deref(),
        Some(new_report.id.as_str()),
        "新 attempt 应指向新报告"
    );
    assert!(st2.conflicts.is_empty(), "两次运行结果一致，不产生冲突");

    // Suppression count is not incremented by an explicit retry.
    assert_eq!(task2.suppressed_count, 1);

    // Events: one task_retried with explicit_retry, no extra task_created.
    let events2 = app.all_events(&pid).await;
    assert_eq!(event_count(&events2, "task_created"), 1);
    assert_eq!(
        event_count(&events2, "task_suppressed"),
        1,
        "明确重试不应再次被抑制"
    );
    assert_eq!(event_count(&events2, "task_retried"), 1);
    let retried_events = events_of_kind(&events2, "task_retried");
    let retry_payload = &retried_events[0].payload;
    assert_eq!(
        retry_payload.get("task_id").and_then(Value::as_str),
        Some(task2.id.as_str())
    );
    assert_eq!(
        retry_payload.get("attempt_id").and_then(Value::as_str),
        Some(new_attempt.id.as_str())
    );
    assert_eq!(
        retry_payload.get("attempt_no").and_then(Value::as_i64),
        Some(2)
    );
    assert_eq!(
        retry_payload.get("reason").and_then(Value::as_str),
        Some("explicit_retry"),
        "重试原因应区分用户明确重试与新材料证据"
    );
    assert_eq!(
        event_count(&events2, "task_started"),
        2,
        "两个 attempt 各启动一次"
    );

    // Explicit retry consumed exactly one new planner round (round 3) and the
    // subsequent report one more (round 4); old report and new report both
    // remain traceable in their respective rounds.
    assert_eq!(planner.calls(), 4);
    assert_eq!(st2.runs.len(), 4);
    assert_eq!(
        st2.runs.iter().map(|r| r.round_no).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert!(st2.runs.iter().all(|r| r.status == "committed"));
    let contexts = planner.contexts();
    assert_eq!(contexts.len(), 4);
    assert_eq!(contexts[2].planning_reason, "retry");
    assert!(
        contexts[2].retry_granted,
        "明确重试轮应标记 retry_granted=true"
    );
    assert!(
        contexts[2]
            .new_messages
            .iter()
            .any(|m| m.content == retry_message && m.grant_retry),
        "重试轮上下文应携带明确重试消息：{:?}",
        contexts[2].new_messages
    );
    assert_eq!(contexts[2].new_reports.len(), 0);
    assert_eq!(
        contexts[2].tasks[0]
            .latest_report
            .as_ref()
            .map(|r| r.id.clone()),
        Some(old_report.id.clone()),
        "明确重试时 planner 仍应看到旧报告"
    );
    assert_eq!(contexts[3].planning_reason, "new_reports");
    assert!(
        contexts[3]
            .new_reports
            .iter()
            .any(|r| r.id == new_report.id),
        "重试后的新报告应进入下一轮上下文"
    );

    // The retry message is persisted and processed, with grant_retry visible.
    let stored_msg = st2
        .messages
        .iter()
        .find(|m| m.content == retry_message)
        .unwrap_or_else(|| panic!("重试消息未持久化：{:?}", st2.messages));
    assert!(stored_msg.grant_retry);
    assert!(!stored_msg.force_redo);
    assert_eq!(
        stored_msg.processed_round,
        Some(3),
        "重试消息应在第 3 轮被处理"
    );

    // Everything settles: no more planner rounds after the new report.
    quiet_ms(400).await;
    let final_state = app.get_state(&pid).await;
    assert_eq!(planner.calls(), 4);
    assert_eq!(final_state.runs.len(), 4);
    assert_eq!(final_state.reports.len(), 2);
    assert_eq!(final_state.tasks.len(), 1);
    assert_eq!(final_state.tasks[0].attempt_count, 2);

    app.shutdown().await;
}
