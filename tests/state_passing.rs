//! Normalized state passing tests:
//! - structured `state_updates` persist to knowledge_items/knowledge_evidence
//! - retract/supersede keep history and update the compatibility state view
//! - the next DecisionContext receives normalized knowledge with evidence refs
//! - read_evidence reads reports, task logs, snapshot files and the task ledger

mod common;

use baton::types::*;
use common::*;
use serde_json::json;
use std::time::Duration;

fn knowledge_input(text: &str, refs: Vec<String>) -> KnowledgeInput {
    KnowledgeInput {
        text: text.to_string(),
        evidence_refs: refs,
        confidence: Some("high".to_string()),
        verify_by: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn structured_state_updates_persist_and_reach_next_context() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_waiting("awaiting_user", "等待用户补充"));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("分析附件")
                .title("状态传递")
                .text("notes.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "初始等待", Duration::from_secs(15), |st| {
            st.problem.status == ProblemStatus::WaitingUser
        })
        .await;
    let material_id = st.materials[0].id.clone();

    // Round 2: add structured fact/assumption/excluded with evidence refs.
    let plan2 = PlanOutput {
        state_updates: Some(StateUpdates {
            add_facts: vec![knowledge_input(
                "notes.txt 是文本文件",
                vec![format!("material:{material_id}")],
            )],
            add_assumptions: vec![KnowledgeInput {
                text: "内容可能是 UTF-8".to_string(),
                evidence_refs: Vec::new(),
                confidence: Some("medium".to_string()),
                verify_by: Some("检查编码".to_string()),
            }],
            add_excluded: vec![KnowledgeInput {
                text: "不是压缩包".to_string(),
                evidence_refs: Vec::new(),
                confidence: None,
                verify_by: None,
            }],
            retract: Vec::new(),
            supersede: Vec::new(),
        }),
        conclusion: Some("已记录初始认知".to_string()),
        ..empty_plan()
    };
    planner.push_plan(plan2);
    app.message(&pid, "记录当前认知", false, false).await;
    let st = app
        .wait_state(
            &pid,
            "结构化状态提交",
            Duration::from_secs(15),
            |st| {
                st.knowledge.len() == 3
                    && st.knowledge.iter().all(|item| item.status == "active")
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let fact = st
        .knowledge
        .iter()
        .find(|item| item.kind == "fact")
        .expect("fact item");
    assert_eq!(fact.text, "notes.txt 是文本文件");
    assert_eq!(fact.confidence, "high");
    assert_eq!(fact.evidence_refs.len(), 1);
    assert_eq!(fact.evidence_refs[0].kind, "material");
    assert_eq!(fact.evidence_refs[0].id, material_id);
    let assumption = st
        .knowledge
        .iter()
        .find(|item| item.kind == "assumption")
        .expect("assumption item");
    assert_eq!(assumption.verify_by.as_deref(), Some("检查编码"));
    assert!(st
        .state
        .claims
        .contains(&"notes.txt 是文本文件".to_string()));
    assert!(st
        .state
        .assumptions
        .contains(&"内容可能是 UTF-8".to_string()));
    assert!(st.state.excluded.contains(&"不是压缩包".to_string()));

    // Round 3: retract the fact and supersede the assumption.
    let old_assumption_id = assumption.id.clone();
    let plan3 = PlanOutput {
        state_updates: Some(StateUpdates {
            add_facts: Vec::new(),
            add_assumptions: Vec::new(),
            add_excluded: Vec::new(),
            retract: vec![fact.id.clone()],
            supersede: vec![SupersedeInput {
                old: old_assumption_id.clone(),
                new: knowledge_input(
                    "已确认 notes.txt 为 UTF-8",
                    vec![format!("material:{material_id}")],
                ),
            }],
        }),
        conclusion: Some("已更新认知".to_string()),
        ..empty_plan()
    };
    planner.push_plan(plan3);
    app.message(&pid, "更正认知", false, false).await;
    let st = app
        .wait_state(
            &pid,
            "撤回与替换状态",
            Duration::from_secs(15),
            |st| {
                st.knowledge
                    .iter()
                    .any(|item| item.text == "已确认 notes.txt 为 UTF-8" && item.status == "active")
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    let fact = st
        .knowledge
        .iter()
        .find(|item| item.id == fact.id)
        .expect("retracted fact history");
    assert_eq!(fact.status, "retracted");
    let old_assumption = st
        .knowledge
        .iter()
        .find(|item| item.id == old_assumption_id)
        .expect("superseded assumption history");
    assert_eq!(old_assumption.status, "superseded");
    let new_assumption = st
        .knowledge
        .iter()
        .find(|item| item.text == "已确认 notes.txt 为 UTF-8")
        .expect("new assumption");
    assert_eq!(new_assumption.status, "active");
    assert_eq!(
        new_assumption.supersedes.as_deref(),
        Some(old_assumption_id.as_str())
    );
    assert!(!st
        .state
        .claims
        .contains(&"notes.txt 是文本文件".to_string()));
    assert!(st
        .state
        .assumptions
        .contains(&"已确认 notes.txt 为 UTF-8".to_string()));
    assert!(!st
        .state
        .assumptions
        .contains(&"内容可能是 UTF-8".to_string()));

    // Trigger one more round so the next decision context is built from the
    // updated normalized knowledge.
    planner.push_plan(plan_waiting("awaiting_user", "查看更新后的上下文"));
    app.message(&pid, "查看上下文", false, false).await;
    wait_until_ok("下一轮决策上下文", Duration::from_secs(15), || async {
        planner.contexts().len() >= 4
    })
    .await;
    let contexts = planner.contexts();
    let last = contexts.last().expect("decision context captured");
    assert!(last.knowledge.iter().any(|item| {
        item.text == "已确认 notes.txt 为 UTF-8"
            && item
                .evidence_refs
                .iter()
                .any(|r| r.kind == "material" && r.id == material_id)
    }));
    assert!(last.knowledge.iter().all(|item| item.status == "active"));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_evidence_reads_report_log_snapshot_and_ledger() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "生成证据",
        "printf 'evidence-line\\n' > out.txt; printf '\\000\\001\\002\\377binary' > blob.bin; echo evidence-stdout",
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("生成可读取证据").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "证据任务完成", Duration::from_secs(20), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && st.reports[0].processed_round.is_some()
        })
        .await;
    let report_id = st.reports[0].id.clone();
    let snapshot_id = st.reports[0].snapshot_id.clone().expect("snapshot id");
    let task_id = st.tasks[0].id.clone();

    planner.push_plan(plan_with_tasks(vec![
        TaskSpec {
            kind: TaskKind::ReadEvidence,
            title: "读取报告".to_string(),
            input: json!({"kind": "report", "id": report_id, "max_chars": 2000}),
            requirements: Vec::new(),
        },
        TaskSpec {
            kind: TaskKind::ReadEvidence,
            title: "读取任务日志".to_string(),
            input: json!({"kind": "task_log", "id": report_id, "max_chars": 2000}),
            requirements: Vec::new(),
        },
        TaskSpec {
            kind: TaskKind::ReadEvidence,
            title: "读取快照文件".to_string(),
            input: json!({"kind": "snapshot_file", "id": snapshot_id, "path": "out.txt", "max_chars": 2000}),
            requirements: Vec::new(),
        },
        TaskSpec {
            kind: TaskKind::ReadEvidence,
            title: "读取二进制快照文件".to_string(),
            input: json!({"kind": "snapshot_file", "id": snapshot_id, "path": "blob.bin", "max_chars": 2000}),
            requirements: Vec::new(),
        },
        TaskSpec {
            kind: TaskKind::ReadEvidence,
            title: "读取任务台账".to_string(),
            input: json!({"kind": "task_ledger", "max_chars": 4000}),
            requirements: Vec::new(),
        },
    ]));
    app.message(&pid, "读取背景证据", false, false).await;
    let st = app
        .wait_state(
            &pid,
            "背景证据读取完成",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 6
                    && st
                        .tasks
                        .iter()
                        .all(|task| task.status == TaskStatus::Completed)
                    && st.reports.len() == 6
                    && st
                        .reports
                        .iter()
                        .all(|report| report.processed_round.is_some())
            },
        )
        .await;
    let report_for = |title: &str| {
        let task = st
            .tasks
            .iter()
            .find(|task| task.title == title)
            .unwrap_or_else(|| panic!("task {title} missing"));
        st.reports
            .iter()
            .find(|report| report.task_id == task.id)
            .unwrap_or_else(|| panic!("report for {title} missing"))
    };
    let report_text = report_for("读取报告").known.join("\n");
    assert!(report_text.contains("evidence-stdout"), "{report_text}");
    assert!(report_text.contains(&report_id), "{report_text}");
    assert!(report_text.contains("报告 digest："), "{report_text}");
    let log_text = report_for("读取任务日志").known.join("\n");
    assert!(log_text.contains("evidence-stdout"), "{log_text}");
    let snapshot_text = report_for("读取快照文件").known.join("\n");
    assert!(snapshot_text.contains("evidence-line"), "{snapshot_text}");
    let binary_text = report_for("读取二进制快照文件").known.join("\n");
    assert!(binary_text.contains("[binary file]"), "{binary_text}");
    assert!(binary_text.contains("head_hex="), "{binary_text}");
    assert!(binary_text.contains("sha256="), "{binary_text}");
    let ledger_text = report_for("读取任务台账").known.join("\n");
    assert!(ledger_text.contains(&task_id), "{ledger_text}");
    assert!(ledger_text.contains("status=completed"), "{ledger_text}");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_evidence_rejects_cross_problem_snapshot() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "生成快照",
        "echo snapshot-data > secret.txt",
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let first = app
        .create(CreateReq::new("题目一").text("notes.txt", "alpha\n"))
        .await;
    let st = app
        .wait_state(
            &first.problem_id,
            "题目一快照完成",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].snapshot_id.is_some()
            },
        )
        .await;
    let snapshot_id = st.reports[0].snapshot_id.clone().unwrap();

    let second = app
        .create(CreateReq::new("题目二").text("other.txt", "beta\n"))
        .await;
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::ReadEvidence,
        title: "跨题读取快照".to_string(),
        input: json!({"kind": "snapshot_file", "id": snapshot_id, "path": "secret.txt"}),
        requirements: Vec::new(),
    }]));
    app.message(&second.problem_id, "尝试跨题读取", false, false)
        .await;
    let st = app
        .wait_state(
            &second.problem_id,
            "跨题快照读取被拒绝",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Failed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Failed);
    assert!(report.error.as_deref().unwrap_or("").contains("快照不存在"));
    assert!(!report.known.join("\n").contains("snapshot-data"));
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_plan_sync_attaches_round_evidence_refs() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec(
        "读取材料",
        "cat notes.txt",
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("旧版计划状态同步").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "旧版任务完成", Duration::from_secs(20), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && st.reports[0].processed_round.is_some()
        })
        .await;
    let report_id = st.reports[0].id.clone();
    // Legacy plan (no state_updates): facts are plain strings.
    let mut legacy_plan = plan_tasks_conclusion(Vec::new(), "旧版结论", &["notes.txt 包含 alpha"]);
    legacy_plan.assumptions = vec!["可能是文本".to_string()];
    planner.push_plan(legacy_plan);
    app.message(&pid, "记录旧版认知", false, false).await;
    let st = app
        .wait_state(&pid, "旧版状态同步", Duration::from_secs(15), |st| {
            st.knowledge
                .iter()
                .any(|item| item.text == "notes.txt 包含 alpha" && item.status == "active")
        })
        .await;
    let fact = st
        .knowledge
        .iter()
        .find(|item| item.text == "notes.txt 包含 alpha")
        .expect("legacy fact item");
    assert!(
        !fact.evidence_refs.is_empty(),
        "legacy fact should receive round evidence refs"
    );
    assert!(
        fact.evidence_refs
            .iter()
            .any(|r| r.kind == "report" || r.kind == "message"),
        "legacy fact should reference the triggering report/message: {:?}",
        fact.evidence_refs
    );
    let _ = report_id;
    app.shutdown().await;
}
