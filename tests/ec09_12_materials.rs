//! EC-09..EC-12 acceptance tests: material boundaries, re-upload versioning and
//! the five-worker dispatch queue.
//!
//! * EC-09 — a text-only target (no attachment) can be created; tasks that need
//!   an attachment wait with a clear, merged missing-material reason while the
//!   rest of the information/conclusion stays readable; supplying the file only
//!   re-runs the affected tasks.
//! * EC-10 — empty files, genuinely unknown formats and uploads over the
//!   per-request byte budget are rejected with stable 4xx error codes and leave
//!   no material, task, event or model call behind. Extension/magic conflicts
//!   follow the documented probe policy (`.bin` without magic is a supported
//!   binary extension; `.dat` without magic is unknown; magic wins over an
//!   unknown or text extension).
//! * EC-11 — re-uploading a different `sample.txt` creates version 2 without
//!   touching version 1 or its blob; both initial and task fingerprints stay
//!   associated with the version they were computed for; old reports and
//!   snapshots remain queryable; unpinned requirements and fingerprint targets
//!   move to v2 while a pinned task still gets v1.
//! * EC-12 — default `max_workers = 5`: exactly five gated tasks run and the
//!   sixth is queued; completion, failure and missing-material outcomes each
//!   free exactly one slot and never start an attempt twice. Dispatch is
//!   validated from `task_started`/`task_finished` events plus attempt rows.

mod common;

use baton::config::AppConfig;
use baton::types::*;
use common::*;
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;

const WORKERS: usize = 5;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn task_status_count(st: &ProblemState, status: TaskStatus) -> usize {
    st.tasks.iter().filter(|t| t.status == status).count()
}

fn report_status_count(st: &ProblemState, status: ReportStatus) -> usize {
    st.reports.iter().filter(|r| r.status == status).count()
}

/// Title suffix number, e.g. `"并发任务-3"` -> 3.
fn suffix_number(title: &str) -> usize {
    title
        .rsplit('-')
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("任务标题缺少数字后缀：{title}"))
}

/// A fingerprint task that requires specific materials. The dedupe key covers
/// kind + input + requirements, so round 1 (unpinned) and round 2 (pinned to
/// v2) are distinct tasks while both keep the same title pattern.
fn fingerprint_spec_req(title: &str, requirements: Vec<MaterialRequirement>) -> TaskSpec {
    TaskSpec {
        kind: TaskKind::Fingerprint,
        title: title.to_string(),
        input: json!({}),
        requirements,
    }
}

/// Assert the HTTP failure shape, status code and a non-empty message.
fn assert_api_error(status: u16, body: &serde_json::Value, want_status: u16, want_code: &str) {
    assert_eq!(
        status, want_status,
        "HTTP 状态不符（期望 {want_status}，实际 {status}）：{body}"
    );
    assert_eq!(
        err_code(body),
        want_code,
        "错误码不符（期望 {want_code}）：{body}"
    );
    assert!(
        !err_message(body).trim().is_empty(),
        "错误信息不能为空：{body}"
    );
}

/// Replay dispatch events: `task_started` claims one of the global worker slots
/// and `task_finished` releases one. Returns `(peak_concurrency, final_balance)`.
///
/// Only valid for scenarios without cancellations/interruption (none of the
/// EC-12 tests cancel attempts); queued cancellations never emit
/// `task_started`, so they are not counted.
fn dispatch_balance(events: &EventsResponse) -> (i64, i64) {
    let mut sorted: Vec<&EventView> = events.events.iter().collect();
    sorted.sort_by_key(|e| e.seq);
    let mut balance = 0i64;
    let mut peak = 0i64;
    for event in sorted {
        match event.kind.as_str() {
            "task_started" => {
                balance += 1;
                peak = peak.max(balance);
            }
            "task_finished" => {
                assert!(
                    balance > 0,
                    "事件顺序异常：task_finished（seq={}）前没有对应的 task_started",
                    event.seq
                );
                balance -= 1;
            }
            _ => {}
        }
    }
    (peak, balance)
}

/// Assert that every attempt row of every task was started exactly once, and
/// that no `task_started` event points at an unknown or repeated attempt.
fn assert_every_attempt_started_once(st: &ProblemState, events: &EventsResponse) {
    let starts = events_of_kind(events, "task_started");
    let mut started_attempts: HashSet<String> = HashSet::new();
    for event in &starts {
        let attempt_id = event
            .payload
            .get("attempt_id")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("task_started 缺少 attempt_id：{event:?}"))
            .to_string();
        assert!(
            started_attempts.insert(attempt_id.clone()),
            "attempt {attempt_id} 被重复启动（task_started 事件重复）"
        );
    }
    for task in &st.tasks {
        let task_starts = starts
            .iter()
            .filter(|e| e.payload.get("task_id").and_then(|v| v.as_str()) == Some(task.id.as_str()))
            .count();
        assert_eq!(
            task_starts,
            task.attempts.len(),
            "任务 {} 的启动次数与 attempt 数不一致（attempts={:?}）",
            task.title,
            task.attempts
                .iter()
                .map(|a| format!("{}#{}", a.id, a.attempt_no))
                .collect::<Vec<_>>()
        );
        for attempt in &task.attempts {
            assert!(
                started_attempts.contains(&attempt.id),
                "任务 {} 的 attempt {} 从未启动",
                task.title,
                attempt.id
            );
        }
    }
    let total_attempts: usize = st.tasks.iter().map(|t| t.attempts.len()).sum();
    assert_eq!(
        starts.len(),
        total_attempts,
        "task_started 总次数应等于 attempts 总数（每次 attempt 恰好一次）"
    );
}

fn start_events_for_task<'a>(events: &'a EventsResponse, task_id: &str) -> Vec<&'a EventView> {
    events_of_kind(events, "task_started")
        .into_iter()
        .filter(|e| e.payload.get("task_id").and_then(|v| v.as_str()) == Some(task_id))
        .collect()
}

fn finish_events_for_task<'a>(events: &'a EventsResponse, task_id: &str) -> Vec<&'a EventView> {
    events_of_kind(events, "task_finished")
        .into_iter()
        .filter(|e| e.payload.get("task_id").and_then(|v| v.as_str()) == Some(task_id))
        .collect()
}

fn json_of<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).expect("serialize test value")
}

// ===========================================================================
// EC-09 — pure-text target, missing attachment, recovery and targeted rerun
// ===========================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec09_text_only_target_waits_for_attachment_and_requeues_only_affected_tasks() {
    const GOAL: &str = "分析题目材料并统计行数";
    const NEEDED: &str = "needed.txt";
    const NEEDED_CONTENT: &str = "line one\nline two\n";
    const CONCLUSION: &str = "已记录文字目标；附件 needed.txt 到达前只等待，不重复调用模型。";
    const FACT: &str = "题目只有文字目标，暂无附件";

    let planner = ScriptedPlanner::new();
    // Round 1: one task runnable without material, two tasks that require
    // `needed.txt` (both a text_analysis and a shell task), plus a conclusion
    // and facts that must stay readable while the two tasks wait.
    planner.push_plan(PlanOutput {
        state_updates: None,
        facts: vec![FACT.to_string()],
        assumptions: vec!["需要 needed.txt 才能继续分析".to_string()],
        excluded: Vec::new(),
        tasks: vec![
            shell_spec("纯文字即可执行的任务", "printf 'text-only-task-output\\n'"),
            text_spec("缺件文本分析任务", "lines", NEEDED, vec![req(NEEDED)]),
            shell_spec_req(
                "缺件读取任务",
                "cat needed.txt; printf 'needed-read-done\\n'",
                vec![req(NEEDED)],
            ),
        ],
        conclusion: Some(CONCLUSION.to_string()),
        waiting: None,
    });

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;

    // EC-09: creating a problem with a pure-text target (no files) returns 201.
    let (status, value) = app
        .create_raw(CreateReq::new(GOAL).title("EC-09 纯文字目标"))
        .await;
    assert_eq!(status, 201, "纯文字目标创建题目应返回 201：{value}");
    let created: CreateProblemResponse =
        serde_json::from_value(value).expect("parse CreateProblemResponse");
    let pid = created.problem_id.clone();
    assert!(!created.replayed, "首次创建不应是回放");
    assert_eq!(created.state.problem.target, GOAL);
    assert!(
        created.state.materials.is_empty(),
        "没有上传附件时 materials 必须为空"
    );

    // Two tasks wait for the missing attachment, the third finishes; the model
    // is called only for the initial plan plus the round driven by the one
    // completed report. Waiting reports never trigger extra model calls.
    let waiting = app
        .wait_state(
            &pid,
            "纯文字目标创建成功；2 个任务缺件等待、1 个完成",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 3
                    && task_status_count(st, TaskStatus::Completed) == 1
                    && task_status_count(st, TaskStatus::WaitingMaterial) == 2
                    && st.reports.len() == 3
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.missing_materials.len() == 1
                    && st.missing_materials[0].task_ids.len() == 2
                    && st.missing_materials[0].report_ids.len() == 2
            },
        )
        .await;

    // Pure-text target + facts + conclusion remain visible while waiting.
    // (Assumptions are per-round hypotheses and are intentionally replaced by
    // the next round's plan; EC-09 only requires the already-recorded facts,
    // target and conclusion to stay readable.)
    assert_eq!(waiting.problem.target, GOAL);
    assert!(
        waiting.state.claims.iter().any(|f| f == FACT),
        "等待缺件时已有事实应可查看：{:?}",
        waiting.state.claims
    );
    assert!(
        waiting.conclusions.iter().any(|c| c.content == CONCLUSION),
        "等待缺件时已有结论应可查看：{:?}",
        waiting
            .conclusions
            .iter()
            .map(|c| c.content.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(waiting.conclusions.len(), 1);

    // Planner saw a material-less context first, then one report-driven round.
    assert_eq!(planner.calls(), 2, "初始计划 + 唯一完成报告触发的一轮");
    let contexts = planner.contexts();
    assert!(
        contexts[0].materials.is_empty(),
        "纯文字目标的首轮上下文不应有材料"
    );
    assert_eq!(contexts[0].target, GOAL);
    assert_eq!(contexts[1].planning_reason, "new_reports");

    // The ready task completed without any attachment.
    let ready_task = task_by_title(&waiting, "纯文字即可执行的任务").clone();
    assert_eq!(ready_task.status, TaskStatus::Completed);
    assert_eq!(ready_task.attempt_count, 1);
    assert_eq!(ready_task.attempts.len(), 1);
    assert_eq!(ready_task.attempts[0].attempt_no, 1);
    assert!(
        ready_task.attempts[0].material_versions.is_empty(),
        "无附件任务的 attempt 不应关联材料：{:?}",
        ready_task.attempts[0].material_versions
    );
    let ready_report = ready_task.latest_report.as_ref().expect("无附件任务报告");
    assert_eq!(ready_report.status, ReportStatus::Completed);
    assert!(
        ready_report
            .known
            .iter()
            .any(|k| k.contains("text-only-task-output")),
        "无附件任务应正常产出结果：{:?}",
        ready_report.known
    );
    let ready_report_id = ready_report.id.clone();
    let ready_report_json = json_of(ready_report);
    assert!(
        contexts[1]
            .new_reports
            .iter()
            .any(|r| r.id == ready_report_id),
        "完成报告应进入下一轮上下文：{:?}",
        contexts[1]
            .new_reports
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>()
    );

    // Both missing-material tasks wait on the same merged group, with a clear
    // blocker reason and an independent report + snapshot each.
    let waiting_tasks: Vec<TaskView> = waiting
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::WaitingMaterial)
        .cloned()
        .collect();
    assert_eq!(waiting_tasks.len(), 2);
    let mut waiting_task_ids: Vec<String> = waiting_tasks.iter().map(|t| t.id.clone()).collect();
    waiting_task_ids.sort();
    for task in &waiting_tasks {
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::WaitingMaterial);
        assert!(
            task.attempts[0].material_versions.is_empty(),
            "等待缺件的首次 attempt 未使用任何材料"
        );
        let report = task.latest_report.as_ref().expect("缺件报告");
        assert_eq!(report.status, ReportStatus::WaitingMaterial);
        assert!(!report.late);
        assert!(report.processed_round.is_some(), "缺件报告应已被处理或抑制");
        assert!(
            report.blockers.iter().any(|b| {
                b.code == "missing_material"
                    && b.name.as_deref() == Some(NEEDED)
                    && b.sha256.is_none()
            }),
            "缺件 blocker 应说明缺少的文件名：{:?}",
            report.blockers
        );
        assert!(
            report.snapshot_id.is_some(),
            "等待缺件的 attempt 应保留快照"
        );
        assert!(
            report.summary.contains(NEEDED) || report.summary.contains("缺少"),
            "缺件摘要应明确：{}",
            report.summary
        );
    }
    assert_eq!(waiting.progress.tasks_waiting, 2);
    assert_eq!(waiting.progress.tasks_running, 0);
    assert_eq!(waiting.progress.tasks_queued, 0);

    let group = &waiting.missing_materials[0];
    assert_eq!(group.name, NEEDED);
    assert_eq!(group.expected_sha256, None);
    let mut grouped_tasks = group.task_ids.clone();
    grouped_tasks.sort();
    assert_eq!(
        grouped_tasks, waiting_task_ids,
        "合并提示应列出两项受影响任务"
    );
    assert_eq!(group.task_titles.len(), 2);
    assert_eq!(group.report_ids.len(), 2);
    assert!(
        group.current_versions.is_empty(),
        "尚无同名材料版本：{:?}",
        group.current_versions
    );
    assert!(
        group.message.contains(NEEDED),
        "合并提示应说明缺件名称：{}",
        group.message
    );
    let reason = waiting
        .problem
        .waiting_reason
        .as_ref()
        .expect("缺件等待原因");
    assert_eq!(reason.code, WaitingCode::MissingMaterial);
    assert!(
        reason.message.contains("补充") || reason.message.contains("缺"),
        "等待原因应提示补充附件：{}",
        reason.message
    );

    // While waiting for material the model must not be called again.
    let waiting_event_len = app.all_events(&pid).await.events.len();
    quiet_ms(800).await;
    let still_waiting = app.get_state(&pid).await;
    assert_eq!(planner.calls(), 2, "缺件等待期间不得再调用模型");
    assert_eq!(still_waiting.usage.workflow_calls, 2);
    assert_eq!(still_waiting.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        waiting_event_len,
        "缺件等待期间不应产生新事件"
    );
    assert_eq!(
        task_status_count(&still_waiting, TaskStatus::WaitingMaterial),
        2
    );

    // Supply the single missing attachment once.
    let uploaded = app
        .upload(
            &pid,
            UploadReq::new()
                .text(NEEDED, NEEDED_CONTENT)
                .request_id("ec09-upload-needed"),
        )
        .await;
    assert_eq!(uploaded.materials.len(), 1);
    let material_id = uploaded.materials[0].id.clone();
    assert_eq!(
        uploaded.materials[0].sha256,
        sha256_hex(NEEDED_CONTENT.as_bytes())
    );

    // Only the two affected tasks are re-run; the already completed task keeps
    // its single attempt and its report.
    let done = app
        .wait_state(
            &pid,
            "补交后仅缺件任务重跑并完成",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 3
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.reports.len() == 5
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.missing_materials.is_empty()
            },
        )
        .await;

    // Task identities are stable: no new tasks were created by the upload.
    let mut final_task_ids: Vec<String> = done.tasks.iter().map(|t| t.id.clone()).collect();
    final_task_ids.sort();
    let mut before_task_ids: Vec<String> = waiting.tasks.iter().map(|t| t.id.clone()).collect();
    before_task_ids.sort();
    assert_eq!(final_task_ids, before_task_ids, "补交材料不应新建任务");
    assert_eq!(done.tasks.len(), 3);
    assert!(done.missing_materials.is_empty(), "补交后缺件提示应清除");
    assert!(
        done.problem
            .waiting_reason
            .as_ref()
            .map(|w| w.code != WaitingCode::MissingMaterial)
            .unwrap_or(true),
        "补交后不应再显示缺件原因：{:?}",
        done.problem.waiting_reason
    );

    // Earlier facts/conclusion are still there.
    assert!(done.state.claims.iter().any(|f| f == FACT));
    assert!(done.conclusions.iter().any(|c| c.content == CONCLUSION));

    // The ready task was not re-run and its old report was not replaced.
    let ready_after = task_by_title(&done, "纯文字即可执行的任务");
    assert_eq!(ready_after.attempt_count, 1, "无附件任务不应被重排");
    assert_eq!(ready_after.attempts.len(), 1);
    assert_eq!(ready_after.status, TaskStatus::Completed);
    let ready_report_after =
        report_by_attempt(&done, &ready_after.attempts[0].id).expect("旧报告应仍可查");
    assert_eq!(ready_report_after.id, ready_report_id);
    assert_eq!(
        json_of(ready_report_after),
        ready_report_json,
        "无附件任务的旧报告不应被覆盖"
    );

    // Each affected task gained exactly one new attempt that used the uploaded
    // material version; the waiting attempt and its report are retained.
    for task in &waiting_tasks {
        let after = task_by_title(&done, &task.title);
        assert_eq!(after.id, task.id);
        assert_eq!(after.status, TaskStatus::Completed);
        assert_eq!(
            after.attempt_count, 2,
            "任务 {} 只应新增一次尝试",
            task.title
        );
        assert_eq!(after.attempts.len(), 2);
        let first = after
            .attempts
            .iter()
            .find(|a| a.attempt_no == 1)
            .expect("首次等待 attempt");
        let second = after
            .attempts
            .iter()
            .find(|a| a.attempt_no == 2)
            .expect("补交后的 attempt");
        assert_eq!(first.id, task.attempts[0].id);
        assert_eq!(first.status, AttemptStatus::WaitingMaterial);
        assert!(!first.is_current);
        assert_eq!(second.status, AttemptStatus::Completed);
        assert!(second.is_current, "新 attempt 应成为 current");
        assert_eq!(
            after.current_attempt_id.as_deref(),
            Some(second.id.as_str())
        );
        assert_eq!(
            second.material_versions,
            vec![material_id.clone()],
            "补交后的 attempt 必须使用新上传的材料版本"
        );
        assert!(second.snapshot_id.is_some());

        // Old waiting report is kept as-is; the new report is the latest one.
        let old_report = report_by_attempt(&done, &first.id).expect("旧等待报告应保留");
        assert_eq!(old_report.status, ReportStatus::WaitingMaterial);
        assert!(old_report.snapshot_id.is_some());
        let new_report = report_by_attempt(&done, &second.id).expect("新完成报告");
        assert_eq!(new_report.status, ReportStatus::Completed);
        assert!(!new_report.late);
        assert!(new_report.processed_round.is_some());
        assert_eq!(
            after.latest_report.as_ref().map(|r| r.id.as_str()),
            Some(new_report.id.as_str())
        );
        assert!(
            new_report.known.iter().any(|k| {
                if task.title.contains("文本分析") {
                    k.contains("line_count=2")
                } else {
                    k.contains("needed-read-done") && k.contains("line one")
                }
            }),
            "补交后的报告应基于新内容：{:?}",
            new_report.known
        );
        let workspace = app.data_dir().join(&second.workspace_path);
        assert_eq!(
            read_to_string(&workspace.join(NEEDED)),
            NEEDED_CONTENT,
            "补交后的工作区应包含上传内容"
        );
    }

    // Report/snapshot accounting: 1 completed + 2 waiting + 2 completed.
    assert_eq!(report_status_count(&done, ReportStatus::Completed), 3);
    assert_eq!(report_status_count(&done, ReportStatus::WaitingMaterial), 2);
    assert_eq!(done.reports.len(), 5);
    assert_eq!(done.snapshots.len(), 5);

    // Event accounting: only the two affected tasks were requeued; nothing was
    // duplicated or cancelled; every attempt started exactly once.
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 3, "不应新建任务");
    assert_eq!(event_count(&events, "task_started"), 5, "3 初始 + 2 重排");
    assert_eq!(event_count(&events, "task_finished"), 5);
    assert_eq!(event_count(&events, "report_received"), 5);
    assert_eq!(event_count(&events, "snapshot_created"), 5);
    assert_eq!(event_count(&events, "task_retried"), 0);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_eq!(event_count(&events, "tasks_requeued"), 1);
    assert_eq!(event_count(&events, "task_requeued"), 2);
    let requeued = events_of_kind(&events, "tasks_requeued");
    let mut requeued_ids: Vec<String> = requeued[0]
        .payload
        .get("task_ids")
        .and_then(|v| v.as_array())
        .expect("tasks_requeued.task_ids")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    requeued_ids.sort();
    assert_eq!(requeued_ids, waiting_task_ids, "只应重排受影响的两项任务");
    assert!(
        !requeued_ids.contains(&ready_task.id),
        "已完成的无附件任务不得被重排"
    );
    assert_every_attempt_started_once(&done, &events);
    let (peak, final_balance) = dispatch_balance(&events);
    assert!(peak <= WORKERS as i64, "并发数 {peak} 超过 {WORKERS}");
    assert_eq!(final_balance, 0);

    // Post-upload rounds are report-driven and only ever carry completed
    // reports; waiting-material reports are never sent to the planner.
    let post_upload_contexts: Vec<_> = planner.contexts().into_iter().skip(2).collect();
    assert!(
        !post_upload_contexts.is_empty(),
        "补交后应至少有一轮由完成报告驱动的决策"
    );
    assert!(
        planner.calls() <= 4,
        "至多应有 2 轮由两份完成报告驱动的决策，实际 {}",
        planner.calls()
    );
    for ctx in &post_upload_contexts {
        assert!(
            !ctx.new_reports.is_empty(),
            "补交后的决策轮必须由报告驱动：reason={}",
            ctx.planning_reason
        );
        assert!(
            ctx.new_reports
                .iter()
                .all(|r| r.status == ReportStatus::Completed),
            "缺件等待报告不得进入模型上下文：{:?}",
            ctx.new_reports
                .iter()
                .map(|r| (r.id.clone(), r.status))
                .collect::<Vec<_>>()
        );
        assert_eq!(ctx.planning_reason, "new_reports");
    }

    // Stable while idle after recovery.
    let calls_after = planner.calls();
    quiet_ms(700).await;
    assert_eq!(planner.calls(), calls_after, "恢复后不应再有额外模型调用");
    let settled = app.get_state(&pid).await;
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        settled.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        5
    );
    assert_eq!(settled.reports.len(), 5);

    app.shutdown().await;
}

// ===========================================================================
// EC-10 — upload boundaries
// ===========================================================================

/// EC-10: empty file, unknown format and over-limit uploads are rejected with
/// stable 4xx errors, both on create and on material upload, and leave no
/// material, task, event or model call behind.
///
/// The per-request upload budget is deliberately configured to 1024 bytes so
/// the tests stay tiny and deterministic (`AppConfig::max_upload_bytes`).
/// Note: `prepare_files` rejects the request total before per-file probing, so
/// an over-limit upload surfaces as `payload_too_large` (HTTP 413); the
/// per-file `file_too_large` branch is covered by probe unit tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec10_empty_unknown_and_oversized_uploads_are_rejected_without_side_effects() {
    const LIMIT: usize = 1024;
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_upload_bytes = LIMIT;
    })
    .await;
    assert_eq!(app.state.config.max_upload_bytes, LIMIT);
    assert_eq!(app.state.capabilities.max_upload_bytes, LIMIT);
    assert_eq!(app.state.capabilities.max_workers, WORKERS);

    // ---------- create-with-files failures ----------
    // 1) Empty file.
    let (status, body) = app
        .create_raw(
            CreateReq::new("空文件")
                .title("EC-10 empty")
                .file("empty.txt", Vec::<u8>::new()),
        )
        .await;
    assert_api_error(status, &body, 400, "empty_file");
    assert!(
        err_message(&body).contains("空文件"),
        "空文件错误信息应明确：{body}"
    );

    // 2) Unknown extension with plain text (no magic): unknown_format.
    let (status, body) = app
        .create_raw(
            CreateReq::new("未知文本格式")
                .title("EC-10 unknown xyz")
                .file("notes.xyz", b"alpha beta alpha\n".to_vec()),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert!(
        err_message(&body).contains("不支持的附件格式") && err_message(&body).contains("notes.xyz"),
        "未知格式错误信息应包含文件名与原因：{body}"
    );
    assert!(
        err_message(&body).contains("支持的类型"),
        "未知格式错误信息应列出支持类型提示：{body}"
    );

    // 2b) Unknown extension with random bytes and no recognizable magic.
    let (status, body) = app
        .create_raw(
            CreateReq::new("未知二进制格式")
                .title("EC-10 unknown dat")
                .file("mystery.dat", vec![0x01u8, 0x02, 0x03, 0x04, 0x05]),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert!(
        err_message(&body).contains("mystery.dat"),
        "未知二进制错误信息应包含文件名：{body}"
    );

    // 3) Single file larger than the limit.
    let (status, body) = app
        .create_raw(
            CreateReq::new("单文件超限")
                .title("EC-10 oversize single")
                .file("big.txt", "a".repeat(LIMIT + 1)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains(&(LIMIT + 1).to_string())
            && err_message(&body).contains(&LIMIT.to_string())
            && err_message(&body).contains("超过"),
        "超限错误信息应包含实际大小与上限：{body}"
    );

    // 4) Two files under the per-file limit but over the per-request total.
    let (status, body) = app
        .create_raw(
            CreateReq::new("多文件总大小超限")
                .title("EC-10 oversize total")
                .file("a.txt", "a".repeat(600))
                .file("b.txt", "b".repeat(600)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains("1200") && err_message(&body).contains(&LIMIT.to_string()),
        "总大小超限错误信息应包含总字节数与上限：{body}"
    );

    // No failed create may leave a problem, material, task or model call behind.
    assert!(
        app.list_problems().await.problems.is_empty(),
        "失败的创建请求不应生成题目"
    );
    assert_eq!(planner.calls(), 0, "失败的创建请求不应调用模型");

    // ---------- create a valid problem for upload-boundary failures ----------
    let created = app
        .create(
            CreateReq::new("上传边界测试目标")
                .title("EC-10 上传边界")
                .text("sample.txt", "small text\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    let settled = app
        .wait_state(
            &pid,
            "合法创建后空计划收敛",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.runs.len() == 1
                    && st.tasks.is_empty()
            },
        )
        .await;
    assert_eq!(settled.materials.len(), 1);
    assert_eq!(settled.materials[0].filename, "sample.txt");
    assert_eq!(
        settled.materials[0].sha256,
        sha256_hex(b"small text\n"),
        "合法附件应原样保存"
    );
    assert_eq!(planner.calls(), 1, "只有合法创建触发一轮决策");

    let before = app.get_state(&pid).await;
    let events_before = app.all_events(&pid).await;
    let calls_before = planner.calls();
    assert_eq!(before.materials.len(), 1);
    assert_eq!(before.tasks.len(), 0);
    assert_eq!(before.reports.len(), 0);

    // Helper: a failed upload must not change material/task/report/snapshot
    // state, emit events, bump control version or invoke the planner.
    async fn assert_upload_failure_has_no_side_effects(
        app: &TestApp,
        pid: &str,
        before: &ProblemState,
        events_before: &EventsResponse,
    ) {
        let after = app.get_state(pid).await;
        assert_eq!(
            after.materials.len(),
            before.materials.len(),
            "失败上传不应生成材料"
        );
        for (got, want) in after.materials.iter().zip(before.materials.iter()) {
            assert_eq!(json_of(got), json_of(want), "失败上传不应修改既有材料");
        }
        assert_eq!(
            after.tasks.len(),
            before.tasks.len(),
            "失败上传不应生成任务"
        );
        assert_eq!(after.reports.len(), before.reports.len());
        assert_eq!(after.snapshots.len(), before.snapshots.len());
        assert_eq!(
            after.problem.control_version, before.problem.control_version,
            "失败上传不应改变控制版本"
        );
        assert_eq!(after.problem.status, before.problem.status);
        let events_after = app.all_events(pid).await;
        assert_eq!(
            events_after.events.len(),
            events_before.events.len(),
            "失败上传不应产生事件：{:?}",
            event_kinds(&events_after)
        );
        assert_eq!(after.last_event_seq, before.last_event_seq);
        assert_eq!(
            app.state.store.count_running_attempts().await.unwrap(),
            0,
            "失败上传不应产生可运行任务"
        );
    }

    // 1) Upload with no files at all.
    let (status, body) = app.upload_raw(&pid, UploadReq::new()).await;
    assert_api_error(status, &body, 400, "no_files");
    assert!(
        err_message(&body).contains("至少一个附件"),
        "no_files 错误信息应明确：{body}"
    );
    assert_upload_failure_has_no_side_effects(&app, &pid, &before, &events_before).await;
    assert_eq!(planner.calls(), calls_before, "失败上传不应调用模型");

    // 2) Upload of an empty file.
    let (status, body) = app
        .upload_raw(&pid, UploadReq::new().file("empty.txt", Vec::<u8>::new()))
        .await;
    assert_api_error(status, &body, 400, "empty_file");
    assert!(err_message(&body).contains("空文件"));
    assert_upload_failure_has_no_side_effects(&app, &pid, &before, &events_before).await;
    assert_eq!(planner.calls(), calls_before);

    // 3) Upload of an unknown format.
    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new().file("mystery.dat", vec![0x01u8, 0x02, 0x03, 0x04, 0x05]),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert!(err_message(&body).contains("mystery.dat"));
    assert_upload_failure_has_no_side_effects(&app, &pid, &before, &events_before).await;
    assert_eq!(planner.calls(), calls_before);

    // 4) Upload of a single file over the limit.
    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new().file("big.txt", "a".repeat(LIMIT + 1)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains(&(LIMIT + 1).to_string())
            && err_message(&body).contains(&LIMIT.to_string()),
        "超限错误信息应包含实际与上限：{body}"
    );
    assert_upload_failure_has_no_side_effects(&app, &pid, &before, &events_before).await;
    assert_eq!(planner.calls(), calls_before);

    // 5) Upload of two files whose combined size exceeds the total limit.
    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new()
                .file("a.txt", "a".repeat(600))
                .file("b.txt", "b".repeat(600)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains("1200") && err_message(&body).contains(&LIMIT.to_string()),
        "总大小超限错误信息应包含总字节数与上限：{body}"
    );
    assert_upload_failure_has_no_side_effects(&app, &pid, &before, &events_before).await;
    assert_eq!(planner.calls(), calls_before);

    // Only the single valid create exists; no failed upload added a material or
    // a runnable task.
    let problems = app.list_problems().await.problems;
    assert_eq!(problems.len(), 1, "失败的创建不应留下题目：{problems:?}");
    assert_eq!(problems[0].id, pid);
    let final_state = app.get_state(&pid).await;
    assert_eq!(final_state.materials.len(), 1);
    assert_eq!(final_state.materials[0].filename, "sample.txt");
    assert_eq!(final_state.tasks.len(), 0);
    assert_eq!(final_state.reports.len(), 0);
    assert_eq!(final_state.snapshots.len(), 0);
    assert!(final_state.missing_materials.is_empty());
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "material_added"), 1);
    assert_eq!(event_count(&events, "task_created"), 0);
    assert_eq!(event_count(&events, "task_started"), 0);
    assert_eq!(event_count(&events, "round_started"), 1);
    assert_eq!(planner.calls(), calls_before);

    app.shutdown().await;
}

/// EC-10: extension/magic policy as implemented by `probe::classify_file`.
///
/// * A random `.bin` with no magic bytes is **accepted** because `.bin` is a
///   supported binary extension (it is classified as `Binary`, not unknown).
/// * A random `.dat` with no magic is rejected as `unknown_format`.
/// * Magic bytes win over an unknown extension (`.xyz` + ELF) or a text
///   extension (`.txt` + ELF) and refine a binary extension (`.bin` + ELF), as
///   documented in `probe::classify_file`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec10_extension_magic_conflict_policy_matches_implementation() {
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.max_upload_bytes = 1024;
    })
    .await;

    fn elf_bytes() -> Vec<u8> {
        // Minimal ELF magic + header padding; classification only needs magic.
        b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec()
    }

    // 1) Random `.bin` without magic: supported binary extension -> accepted.
    let bin_bytes: Vec<u8> = vec![0xde, 0xad, 0xbe, 0xef, 0x00, 0x01, 0x02, 0x03];
    let (status, value) = app
        .create_raw(
            CreateReq::new("随机 .bin 无魔数")
                .title("EC-10 random bin")
                .file("payload.bin", bin_bytes.clone()),
        )
        .await;
    assert_eq!(status, 201, "`.bin` 是受支持的二进制扩展名：{value}");
    let bin_created: CreateProblemResponse =
        serde_json::from_value(value).expect("parse CreateProblemResponse");
    let bin_pid = bin_created.problem_id.clone();
    assert_eq!(bin_created.state.materials.len(), 1);
    let bin_material = &bin_created.state.materials[0];
    assert_eq!(bin_material.filename, "payload.bin");
    assert_eq!(bin_material.kind, MaterialKind::Binary);
    assert_eq!(bin_material.mime, "application/octet-stream");
    assert_eq!(bin_material.sha256, sha256_hex(&bin_bytes));
    assert_eq!(bin_material.version_no, 1);
    app.wait_state(
        &bin_pid,
        "随机 .bin 创建后空计划收敛",
        Duration::from_secs(20),
        |st| st.problem.status == ProblemStatus::WaitingUser && st.runs.len() == 1,
    )
    .await;
    assert_eq!(planner.calls(), 1);

    // 2) Unknown extension + unknown bytes: unknown_format, no problem created.
    let (status, body) = app
        .create_raw(
            CreateReq::new("未知扩展名与未知内容")
                .title("EC-10 unknown dat")
                .file("mystery.dat", vec![0x01u8, 0x02, 0x03, 0x04, 0x05]),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert!(err_message(&body).contains("mystery.dat"));
    assert_eq!(app.list_problems().await.problems.len(), 1);
    assert_eq!(planner.calls(), 1, "失败创建不应调用模型");

    // 3) Unknown extension + ELF magic: magic wins, accepted as ELF.
    let (status, value) = app
        .create_raw(
            CreateReq::new("未知扩展名但带 ELF 魔数")
                .title("EC-10 xyz elf")
                .file("notes.xyz", elf_bytes()),
        )
        .await;
    assert_eq!(status, 201, "未知扩展名 + 已知魔数应接受：{value}");
    let xyz_created: CreateProblemResponse =
        serde_json::from_value(value).expect("parse CreateProblemResponse");
    let xyz_pid = xyz_created.problem_id.clone();
    let xyz_material = &xyz_created.state.materials[0];
    assert_eq!(xyz_material.filename, "notes.xyz", "文件名保持原样");
    assert_eq!(xyz_material.kind, MaterialKind::Elf, "魔数决定类型");
    assert_eq!(xyz_material.mime, "application/x-elf");
    app.wait_state(
        &xyz_pid,
        "notes.xyz ELF 创建后收敛",
        Duration::from_secs(20),
        |st| st.problem.status == ProblemStatus::WaitingUser && st.runs.len() == 1,
    )
    .await;
    assert_eq!(planner.calls(), 2);

    // 4) Text extension + ELF magic: magic wins over the `.txt` extension.
    let (status, value) = app
        .create_raw(
            CreateReq::new("文本扩展名伪装 ELF")
                .title("EC-10 fake txt")
                .file("fake.txt", elf_bytes()),
        )
        .await;
    assert_eq!(status, 201, ".txt 中装 ELF 应按魔数接受：{value}");
    let fake_created: CreateProblemResponse =
        serde_json::from_value(value).expect("parse CreateProblemResponse");
    let fake_pid = fake_created.problem_id.clone();
    let fake_material = &fake_created.state.materials[0];
    assert_eq!(fake_material.filename, "fake.txt");
    assert_eq!(fake_material.kind, MaterialKind::Elf);
    assert_eq!(fake_material.mime, "application/x-elf");
    app.wait_state(
        &fake_pid,
        "fake.txt ELF 创建后收敛",
        Duration::from_secs(20),
        |st| st.problem.status == ProblemStatus::WaitingUser && st.runs.len() == 1,
    )
    .await;

    // Only the three accepted files produced problems; none of them produced
    // tasks and no failed request left an extra problem behind.
    let problems = app.list_problems().await.problems;
    assert_eq!(problems.len(), 3, "问题列表：{problems:?}");
    assert_eq!(planner.calls(), 3);
    for pid in [&bin_pid, &xyz_pid, &fake_pid] {
        let st = app.get_state(pid).await;
        assert!(st.tasks.is_empty(), "没有任务计划时不应生成任务");
        assert_eq!(st.materials.len(), 1);
        assert_eq!(st.reports.len(), 0);
    }

    app.shutdown().await;
}

// ===========================================================================
// EC-11 — re-upload same filename with different content
// ===========================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec11_same_name_reupload_creates_v2_keeps_old_version_and_old_reports() {
    // v1 hits misc-text-encoding; v2 hits misc-classical-crypto in the local KB.
    const V1_TEXT: &str = "base64 hex 文本分析 词频 行数 utf-8 bom 编码转换\n";
    const V2_TEXT: &str = "凯撒 维吉尼亚 摩斯 古典密码 栅栏 培根\n";
    const KB_V1: &str = "misc-text-encoding";
    const KB_V2: &str = "misc-classical-crypto";
    let sha_v1 = sha256_hex(V1_TEXT.as_bytes());
    let sha_v2 = sha256_hex(V2_TEXT.as_bytes());
    assert_ne!(sha_v1, sha_v2);

    let planner = ScriptedPlanner::new();
    // Round 1: a shell task and a fingerprint task, both reading sample.txt
    // (v1 at this point).
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "旧版基线任务",
            "cat sample.txt; printf 'base-v1-run\\n'",
            vec![req("sample.txt")],
        ),
        fingerprint_spec_req("旧版指纹任务", vec![req("sample.txt")]),
    ]));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("同名重传与版本追踪")
                .title("EC-11 同名重传")
                .text("sample.txt", V1_TEXT),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.materials.len(), 1);
    let v1 = created.state.materials[0].clone();
    assert_eq!(v1.filename, "sample.txt");
    assert_eq!(v1.version_no, 1);
    assert_eq!(v1.sha256, sha_v1);
    assert_eq!(v1.kind, MaterialKind::Text);
    assert!(
        created
            .state
            .fingerprints
            .iter()
            .any(|f| f.kind == "initial" && f.material_id.as_deref() == Some(v1.id.as_str())),
        "创建时应为 v1 生成 initial 指纹"
    );

    // Wait for round 1 tasks, fingerprint records and reports to settle.
    let initial = app
        .wait_state(
            &pid,
            "v1 任务完成、指纹与报告归档",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 2
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.fingerprints.iter().any(|f| {
                        f.kind == "initial" && f.material_id.as_deref() == Some(v1.id.as_str())
                    })
                    && st.fingerprints.iter().any(|f| {
                        f.kind == "task" && f.material_id.as_deref() == Some(v1.id.as_str())
                    })
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;
    assert_eq!(initial.materials.len(), 1);
    assert_eq!(initial.materials[0].sha256, sha_v1);

    // Snapshot the v1 records before the re-upload so we can prove they are
    // byte-for-byte (JSON-for-JSON) untouched afterwards.
    let old_shell_task = task_by_title(&initial, "旧版基线任务").clone();
    let old_shell_attempt = old_shell_task.attempts[0].clone();
    assert_eq!(old_shell_attempt.attempt_no, 1);
    assert_eq!(old_shell_attempt.material_versions, vec![v1.id.clone()]);
    let old_shell_report = report_by_attempt(&initial, &old_shell_attempt.id)
        .expect("v1 基线报告")
        .clone();
    assert_eq!(old_shell_report.status, ReportStatus::Completed);
    assert!(!old_shell_report.late);
    assert!(old_shell_report.processed_round.is_some());
    assert!(
        old_shell_report.known.iter().any(|k| k.contains("base64")),
        "v1 报告应来自 v1 内容：{:?}",
        old_shell_report.known
    );
    assert!(
        !old_shell_report.known.iter().any(|k| k.contains("凯撒")),
        "v1 报告不应包含 v2 内容：{:?}",
        old_shell_report.known
    );
    let old_snapshot_id = old_shell_report
        .snapshot_id
        .clone()
        .expect("v1 报告应关联快照");
    let old_snapshot = initial
        .snapshots
        .iter()
        .find(|s| s.id == old_snapshot_id)
        .expect("v1 快照")
        .clone();
    assert_eq!(old_snapshot.material_versions, vec![v1.id.clone()]);
    assert!(old_snapshot.recoverable);
    let old_report_json = json_of(&old_shell_report);

    let old_fp_task = task_by_title(&initial, "旧版指纹任务").clone();
    let initial_v1_fp = initial
        .fingerprints
        .iter()
        .find(|f| f.kind == "initial" && f.material_id.as_deref() == Some(v1.id.as_str()))
        .expect("v1 initial 指纹")
        .clone();
    let task_v1_fp = initial
        .fingerprints
        .iter()
        .find(|f| f.kind == "task" && f.task_id.as_deref() == Some(old_fp_task.id.as_str()))
        .expect("v1 task 指纹")
        .clone();
    for fp in [&initial_v1_fp, &task_v1_fp] {
        assert_eq!(fp.material_id.as_deref(), Some(v1.id.as_str()));
        assert_eq!(
            fp.status,
            ModuleStatus::Ok,
            "本地知识库应命中 v1 内容：{:?}",
            fp.error
        );
        assert!(
            fp.candidates.iter().any(|c| c.kb_id == KB_V1),
            "v1 指纹应命中 {KB_V1}：{:?}",
            fp.candidates
                .iter()
                .map(|c| c.kb_id.clone())
                .collect::<Vec<_>>()
        );
        assert!(
            fp.candidates
                .iter()
                .all(|c| c.material_version_id.as_deref() == Some(v1.id.as_str())),
            "v1 指纹候选必须关联 v1：{:?}",
            fp.candidates
                .iter()
                .map(|c| c.material_version_id.clone())
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(task_v1_fp.material_id.as_deref(), Some(v1.id.as_str()));
    let initial_v1_fp_json = json_of(&initial_v1_fp);
    let task_v1_fp_json = json_of(&task_v1_fp);
    let v1_json = json_of(&v1);

    // The original blob and the v1 workspace copy are intact before re-upload.
    let v1_blob = app.data_dir().join("blobs").join(&v1.sha256);
    assert_eq!(read_bytes(&v1_blob), V1_TEXT.as_bytes());
    let old_workspace = app.data_dir().join(&old_shell_attempt.workspace_path);
    assert_eq!(read_to_string(&old_workspace.join("sample.txt")), V1_TEXT);
    let initial_snapshot_detail = app.snapshot_detail(&pid, &old_snapshot.id).await;
    let initial_sample_entry = initial_snapshot_detail
        .files
        .iter()
        .find(|f| f.path.ends_with("sample.txt"))
        .expect("v1 快照应包含 sample.txt");
    assert_eq!(initial_sample_entry.sha256, sha_v1);

    // Let all round-1 report rounds finish before scheduling round 2, so the
    // next scripted plan is consumed by the upload-triggered round, not by a
    // lingering report round.
    let calls_before_upload = planner.calls();
    assert_eq!(planner.pending_steps(), 0);
    let initial_event_len = app.all_events(&pid).await.events.len();
    quiet_ms(800).await;
    assert_eq!(planner.calls(), calls_before_upload, "上传前不应再调用模型");
    assert_eq!(app.all_events(&pid).await.events.len(), initial_event_len);
    assert_eq!(
        app.get_state(&pid).await.problem.status,
        ProblemStatus::WaitingUser
    );

    // Round 2 (triggered by the new material): one task pinned to v1, one
    // unpinned task that must pick the latest version (v2), and a fingerprint
    // task pinned to v2.
    planner.push_plan(plan_with_tasks(vec![
        shell_spec_req(
            "固定v1任务",
            "cat sample.txt; printf 'pinned-v1-done\\n'",
            vec![req_sha("sample.txt", &sha_v1)],
        ),
        shell_spec_req(
            "最新v2任务",
            "cat sample.txt; printf 'latest-v2-done\\n'",
            vec![req("sample.txt")],
        ),
        fingerprint_spec_req("新版指纹任务", vec![req_sha("sample.txt", &sha_v2)]),
    ]));

    // Re-upload the same filename with different content -> v2.
    let uploaded = app
        .upload(
            &pid,
            UploadReq::new()
                .text("sample.txt", V2_TEXT)
                .request_id("ec11-upload-v2"),
        )
        .await;

    // v1 is unchanged; v2 is a new version with a different hash/id.
    assert_eq!(uploaded.materials.len(), 2, "两种版本应同时保留");
    let v1_after_upload = uploaded
        .materials
        .iter()
        .find(|m| m.id == v1.id)
        .expect("v1 材料仍在");
    assert_eq!(json_of(v1_after_upload), v1_json, "旧材料记录不得被覆盖");
    let v2 = uploaded
        .materials
        .iter()
        .find(|m| m.sha256 == sha_v2)
        .expect("v2 材料")
        .clone();
    assert_ne!(v2.id, v1.id, "新版本必须使用新的 material id");
    assert_eq!(v2.filename, "sample.txt");
    assert_eq!(v2.version_no, 2, "同名重传应递增 version_no");
    assert_eq!(v2.sha256, sha_v2);
    assert_eq!(v2.kind, MaterialKind::Text);
    assert_eq!(v2.size, V2_TEXT.len() as u64);

    // The v1 fingerprint is untouched, and an initial fingerprint for v2 was
    // created synchronously at upload time and points at v2.
    let initial_v1_after_upload = uploaded
        .fingerprints
        .iter()
        .find(|f| f.id == initial_v1_fp.id)
        .expect("v1 initial 指纹仍在");
    assert_eq!(
        json_of(initial_v1_after_upload),
        initial_v1_fp_json,
        "旧版本 initial 指纹不得被覆盖"
    );
    let task_v1_after_upload = uploaded
        .fingerprints
        .iter()
        .find(|f| f.id == task_v1_fp.id)
        .expect("v1 task 指纹仍在");
    assert_eq!(
        json_of(task_v1_after_upload),
        task_v1_fp_json,
        "旧版本 task 指纹不得被覆盖"
    );
    let initial_v2_fp = uploaded
        .fingerprints
        .iter()
        .find(|f| f.kind == "initial" && f.material_id.as_deref() == Some(v2.id.as_str()))
        .expect("v2 initial 指纹应在上传响应中已生成")
        .clone();
    assert_eq!(initial_v2_fp.status, ModuleStatus::Ok);
    assert!(
        initial_v2_fp.candidates.iter().any(|c| c.kb_id == KB_V2),
        "v2 指纹应命中 {KB_V2}：{:?}",
        initial_v2_fp
            .candidates
            .iter()
            .map(|c| c.kb_id.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        initial_v2_fp
            .candidates
            .iter()
            .all(|c| c.material_version_id.as_deref() == Some(v2.id.as_str())),
        "v2 指纹候选必须关联 v2：{:?}",
        initial_v2_fp
            .candidates
            .iter()
            .map(|c| c.material_version_id.clone())
            .collect::<Vec<_>>()
    );

    // Wait for the three round-2 tasks and all reports to settle.
    let done = app
        .wait_state(
            &pid,
            "重传后新旧任务完成、旧报告可查",
            Duration::from_secs(35),
            |st| {
                st.tasks.len() == 5
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 5
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.snapshots.len() == 5
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    // Both material versions and both blobs are intact.
    assert_eq!(done.materials.len(), 2);
    let v1_final = done
        .materials
        .iter()
        .find(|m| m.id == v1.id)
        .expect("v1 材料仍在");
    assert_eq!(json_of(v1_final), v1_json, "v1 材料记录始终不变");
    let v2_final = done
        .materials
        .iter()
        .find(|m| m.id == v2.id)
        .expect("v2 材料仍在");
    assert_eq!(v2_final.version_no, 2);
    assert_eq!(v2_final.sha256, sha_v2);
    let v2_blob = app.data_dir().join("blobs").join(&sha_v2);
    assert_eq!(read_bytes(&v2_blob), V2_TEXT.as_bytes());
    assert_eq!(
        read_bytes(&v1_blob),
        V1_TEXT.as_bytes(),
        "v1 原件 blob 不得改变"
    );
    assert_eq!(file_sha256(&v1_blob), sha_v1);
    assert_eq!(
        read_to_string(&old_workspace.join("sample.txt")),
        V1_TEXT,
        "v1 旧工作区副本不得被 v2 覆盖"
    );

    // --- pinned task still receives v1 ---
    let pinned_task = task_by_title(&done, "固定v1任务").clone();
    assert_eq!(pinned_task.attempt_count, 1);
    assert_eq!(pinned_task.attempts.len(), 1);
    let pinned_attempt = &pinned_task.attempts[0];
    assert_eq!(pinned_attempt.status, AttemptStatus::Completed);
    assert_eq!(
        pinned_attempt.material_versions,
        vec![v1.id.clone()],
        "固定 v1 的需求必须解析到 v1"
    );
    let pinned_workspace = app.data_dir().join(&pinned_attempt.workspace_path);
    assert_eq!(
        read_to_string(&pinned_workspace.join("sample.txt")),
        V1_TEXT,
        "固定 v1 任务的工作区应收到 v1 内容"
    );
    let pinned_report = pinned_task.latest_report.as_ref().expect("固定v1任务报告");
    assert_eq!(pinned_report.status, ReportStatus::Completed);
    assert!(
        pinned_report.known.iter().any(|k| k.contains("base64")),
        "固定 v1 报告应基于 v1：{:?}",
        pinned_report.known
    );
    assert!(
        !pinned_report.known.iter().any(|k| k.contains("凯撒")),
        "固定 v1 报告不得混入 v2 内容：{:?}",
        pinned_report.known
    );
    assert!(pinned_report.processed_round.is_some());
    let pinned_snapshot = done
        .snapshots
        .iter()
        .find(|s| s.id == pinned_attempt.snapshot_id.clone().unwrap())
        .expect("固定v1任务快照");
    assert!(
        pinned_snapshot.material_versions.contains(&v1.id),
        "固定 v1 快照应记录 v1：{:?}",
        pinned_snapshot.material_versions
    );
    assert!(
        !pinned_snapshot.material_versions.contains(&v2.id),
        "固定 v1 快照不应记录 v2"
    );

    // --- unpinned task picks the latest version (v2) ---
    let latest_task = task_by_title(&done, "最新v2任务").clone();
    assert_eq!(latest_task.attempt_count, 1);
    let latest_attempt = &latest_task.attempts[0];
    assert_eq!(latest_attempt.status, AttemptStatus::Completed);
    assert_eq!(
        latest_attempt.material_versions,
        vec![v2.id.clone()],
        "未固定版本的需求必须使用最新 v2"
    );
    let latest_workspace = app.data_dir().join(&latest_attempt.workspace_path);
    assert_eq!(
        read_to_string(&latest_workspace.join("sample.txt")),
        V2_TEXT,
        "最新版本任务工作区应收到 v2 内容"
    );
    let latest_report = latest_task.latest_report.as_ref().expect("最新v2任务报告");
    assert_eq!(latest_report.status, ReportStatus::Completed);
    assert!(
        latest_report.known.iter().any(|k| k.contains("凯撒"))
            && latest_report
                .known
                .iter()
                .any(|k| k.contains("latest-v2-done")),
        "最新版本报告应基于 v2：{:?}",
        latest_report.known
    );
    assert!(
        !latest_report.known.iter().any(|k| k.contains("base64")),
        "最新版本报告不得混入 v1 内容：{:?}",
        latest_report.known
    );
    assert!(done
        .tasks
        .iter()
        .find(|t| t.id == pinned_task.id)
        .map(|t| t.attempts[0].material_versions == vec![v1.id.clone()])
        .unwrap_or(false));

    // --- round-2 fingerprint task is associated with v2 ---
    let new_fp_task = task_by_title(&done, "新版指纹任务").clone();
    let task_v2_fp = done
        .fingerprints
        .iter()
        .find(|f| f.kind == "task" && f.task_id.as_deref() == Some(new_fp_task.id.as_str()))
        .expect("v2 task 指纹")
        .clone();
    assert_eq!(task_v2_fp.material_id.as_deref(), Some(v2.id.as_str()));
    assert_eq!(task_v2_fp.status, ModuleStatus::Ok);
    assert!(
        task_v2_fp.candidates.iter().any(|c| c.kb_id == KB_V2),
        "v2 task 指纹应命中 {KB_V2}：{:?}",
        task_v2_fp
            .candidates
            .iter()
            .map(|c| c.kb_id.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        task_v2_fp
            .candidates
            .iter()
            .all(|c| c.material_version_id.as_deref() == Some(v2.id.as_str())),
        "v2 task 指纹候选必须关联 v2：{:?}",
        task_v2_fp
            .candidates
            .iter()
            .map(|c| c.material_version_id.clone())
            .collect::<Vec<_>>()
    );
    // Exactly one initial fingerprint per material version and one task
    // fingerprint per fingerprint task; all material-backed candidates point at
    // the matching version, so old and new material evidence never mix.
    // Automatic report fingerprints are separate rows (kind="report",
    // material_id=None): one per completed shell report (the two shell reports
    // from each round; fingerprint task reports are skipped by design).
    let material_fps: Vec<&FingerprintView> = done
        .fingerprints
        .iter()
        .filter(|fp| fp.material_id.is_some())
        .collect();
    assert_eq!(
        material_fps.len(),
        4,
        "材料版本指纹总数：{:?}",
        done.fingerprints
    );
    for fp in &material_fps {
        let material_id = fp.material_id.as_deref().expect("指纹应关联材料版本");
        let version = done
            .materials
            .iter()
            .find(|m| m.id == material_id)
            .unwrap_or_else(|| panic!("指纹指向未知材料：{fp:?}"));
        assert!(
            fp.candidates
                .iter()
                .all(|c| c.material_version_id.as_deref() == Some(version.id.as_str())),
            "指纹 {} 的候选版本与材料版本不一致：{:?}",
            fp.id,
            fp.candidates
                .iter()
                .map(|c| c.material_version_id.clone())
                .collect::<Vec<_>>()
        );
    }
    let report_fps: Vec<&FingerprintView> = done
        .fingerprints
        .iter()
        .filter(|fp| fp.kind == "report")
        .collect();
    assert_eq!(
        report_fps.len(),
        3,
        "三个 shell 报告应各产生一条 report 指纹（指纹任务报告跳过）：{:?}",
        done.fingerprints
    );
    for fp in &report_fps {
        assert!(fp.material_id.is_none(), "report 指纹不绑定材料版本");
        assert!(fp.task_id.is_some());
        assert!(fp.attempt_id.is_some());
        assert!(
            fp.candidates
                .iter()
                .all(|c| c.material_version_id.is_none()),
            "report 指纹候选不应伪造材料版本：{:?}",
            fp.candidates
        );
    }
    let initial_fps: Vec<&FingerprintView> = done
        .fingerprints
        .iter()
        .filter(|f| f.kind == "initial")
        .collect();
    assert_eq!(initial_fps.len(), 2, "每个材料版本一个 initial 指纹");
    assert!(initial_fps
        .iter()
        .any(|f| f.material_id.as_deref() == Some(v1.id.as_str())));
    assert!(initial_fps
        .iter()
        .any(|f| f.material_id.as_deref() == Some(v2.id.as_str())));

    // --- old report, old snapshot and old attempt remain queryable ---
    let old_report_final = report_by_attempt(&done, &old_shell_attempt.id)
        .expect("旧报告在上传后仍可查")
        .clone();
    assert_eq!(
        json_of(&old_report_final),
        old_report_json,
        "旧报告不得被新版本结果覆盖"
    );
    assert_eq!(old_report_final.id, old_shell_report.id);
    let old_snapshot_final = done
        .snapshots
        .iter()
        .find(|s| s.id == old_snapshot_id)
        .expect("旧快照仍在");
    assert!(old_snapshot_final.recoverable);
    assert_eq!(old_snapshot_final.material_versions, vec![v1.id.clone()]);
    let old_snapshot_detail = app.snapshot_detail(&pid, &old_snapshot_id).await;
    let old_sample_entry = old_snapshot_detail
        .files
        .iter()
        .find(|f| f.path.ends_with("sample.txt"))
        .expect("旧快照应包含 sample.txt");
    assert_eq!(
        old_sample_entry.sha256, sha_v1,
        "旧快照中的 sample.txt 必须是 v1 版本"
    );
    let old_attempt_final = done
        .tasks
        .iter()
        .find(|t| t.id == old_shell_task.id)
        .and_then(|t| t.attempts.first())
        .expect("旧 attempt 仍在");
    assert_eq!(old_attempt_final.material_versions, vec![v1.id.clone()]);
    assert_eq!(old_attempt_final.status, AttemptStatus::Completed);

    // --- round-2 context saw both versions; old task ids stable ---
    let contexts = planner.contexts();
    assert!(
        contexts.len() > calls_before_upload,
        "上传应触发一次新的决策轮：calls={} before={}",
        contexts.len(),
        calls_before_upload
    );
    let upload_ctx = &contexts[calls_before_upload];
    assert_eq!(
        upload_ctx.planning_reason, "initial_or_resume",
        "上传新材料应触发 initial_or_resume 轮：{}",
        upload_ctx.planning_reason
    );
    assert_eq!(
        upload_ctx.materials.len(),
        2,
        "上传轮上下文应同时看到 v1 与 v2"
    );
    let mut ctx_versions: Vec<i64> = upload_ctx.materials.iter().map(|m| m.version_no).collect();
    ctx_versions.sort();
    assert_eq!(ctx_versions, vec![1, 2], "上下文应标明版本号 1 与 2");
    assert!(upload_ctx.new_reports.is_empty());
    assert!(upload_ctx.new_messages.is_empty());
    assert_eq!(upload_ctx.tasks.len(), 2, "上传轮仍应看到旧的两项任务");
    assert!(upload_ctx
        .tasks
        .iter()
        .all(|t| t.status == TaskStatus::Completed));
    // Every later round is report-driven and only carries completed reports.
    for ctx in contexts.iter().skip(calls_before_upload + 1) {
        assert!(
            !ctx.new_reports.is_empty(),
            "后续决策轮必须由完成报告驱动：reason={}",
            ctx.planning_reason
        );
        assert!(
            ctx.new_reports
                .iter()
                .all(|r| r.status == ReportStatus::Completed),
            "后续轮不应包含等待/失败报告"
        );
    }

    // Event/attempt accounting: exactly 5 tasks and 5 attempts, each started
    // once; no dedupe suppression, retry or requeue happened.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "material_added"),
        2,
        "创建 + 重传各一次"
    );
    assert_eq!(event_count(&events, "task_created"), 5);
    assert_eq!(event_count(&events, "task_started"), 5);
    assert_eq!(event_count(&events, "task_finished"), 5);
    assert_eq!(event_count(&events, "report_received"), 5);
    assert_eq!(event_count(&events, "snapshot_created"), 5);
    assert_eq!(
        event_count(&events, "task_requeued"),
        0,
        "无等待任务，不应重排"
    );
    assert_eq!(event_count(&events, "task_retried"), 0);
    assert_eq!(event_count(&events, "task_suppressed"), 0);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_every_attempt_started_once(&done, &events);
    let (peak, final_balance) = dispatch_balance(&events);
    assert!(peak <= WORKERS as i64);
    assert_eq!(final_balance, 0);
    let all_task_ids: HashSet<&str> = done.tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(all_task_ids.len(), 5);
    assert!(all_task_ids.contains(old_shell_task.id.as_str()));
    assert!(all_task_ids.contains(old_fp_task.id.as_str()));
    assert_eq!(
        done.tasks.iter().map(|t| t.attempt_count).sum::<i64>(),
        5,
        "每项任务恰好一次尝试"
    );

    // Stable after everything settled.
    let calls_final = planner.calls();
    assert!(
        calls_final >= calls_before_upload + 2 && calls_final <= calls_before_upload + 4,
        "上传轮 + 1..=3 轮完成报告驱动轮，实际 {}（上传前 {}）",
        calls_final,
        calls_before_upload
    );
    quiet_ms(700).await;
    assert_eq!(planner.calls(), calls_final);
    let settled = app.get_state(&pid).await;
    assert_eq!(settled.materials.len(), 2);
    assert_eq!(settled.reports.len(), 5);
    assert_eq!(settled.problem.status, ProblemStatus::WaitingUser);

    app.shutdown().await;
}

// ===========================================================================
// EC-12 — five workers, queued sixth, completion/failure/missing slot release
// ===========================================================================

/// EC-12 (completion release): six gated shell tasks with the default
/// `max_workers = 5`. Exactly five run and the sixth queues; releasing one
/// running task lets the sixth be claimed exactly once. Releasing the rest
/// completes all six with no duplicate starts or attempts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec12_six_gated_tasks_default_five_workers_one_queued_then_release() {
    assert_eq!(
        AppConfig::default().max_workers,
        WORKERS,
        "默认 max_workers 应为 5"
    );

    let gate = Gate::new();
    let names = numbered_names("ec12-fill", 6);
    let specs: Vec<TaskSpec> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let n = i + 1;
            gate.gated_spec(
                &format!("并发任务-{n}"),
                name,
                &format!("printf 'task-{n}-done\\n'"),
            )
        })
        .collect();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(specs));

    // Do not override max_workers: this is the default-configuration test.
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    assert_eq!(app.state.config.max_workers, WORKERS);
    assert_eq!(app.state.capabilities.max_workers, WORKERS);

    let created = app
        .create(CreateReq::new("六个受控 shell 任务验证并发上限").title("EC-12 五并发"))
        .await;
    let pid = created.problem_id.clone();

    // Five tasks reach their gate, the sixth does not start.
    let ready = gate
        .wait_ready_count(&names, WORKERS, Duration::from_secs(20))
        .await;
    assert_eq!(ready.len(), 5, "只允许 5 个任务同时启动");

    let before = app
        .wait_state(
            &pid,
            "恰好 5 个运行、1 个排队",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Running) == 5
                    && task_status_count(st, TaskStatus::Queued) == 1
            },
        )
        .await;

    let queued_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Queued)
        .expect("应有一个排队任务")
        .clone();
    let queued_n = suffix_number(&queued_task.title);
    let queued_name = names[queued_n - 1].clone();
    assert!(
        !gate.ready_path(&queued_name).exists(),
        "排队任务 {queued_name} 绝不能提前启动"
    );
    assert!(!ready.contains(&queued_name), "ready 集合不应包含排队任务");

    // Attempt rows: five running attempts + one queued attempt; no report yet.
    assert_eq!(before.reports.len(), 0);
    assert_eq!(before.snapshots.len(), 0);
    assert_eq!(before.progress.tasks_running, 5);
    assert_eq!(before.progress.tasks_queued, 1);
    assert_eq!(
        app.state.store.count_running_attempts().await.unwrap(),
        5,
        "数据库中的 running attempt 数必须为 5"
    );
    for task in &before.tasks {
        assert_eq!(task.attempt_count, 1, "任务 {}", task.title);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].attempt_no, 1);
        if task.status == TaskStatus::Queued {
            assert_eq!(task.attempts[0].status, AttemptStatus::Queued);
            assert_eq!(task.attempts[0].started_at, None, "排队 attempt 尚未启动");
        } else {
            assert_eq!(task.attempts[0].status, AttemptStatus::Running);
            assert!(task.attempts[0].started_at.is_some());
            assert!(gate
                .ready_path(&names[suffix_number(&task.title) - 1])
                .exists());
        }
    }

    let events_before_release = app.all_events(&pid).await;
    assert_eq!(event_count(&events_before_release, "task_created"), 6);
    assert_eq!(event_count(&events_before_release, "task_started"), 5);
    assert_eq!(event_count(&events_before_release, "task_finished"), 0);
    assert_eq!(event_count(&events_before_release, "report_received"), 0);
    assert_eq!(
        dispatch_balance(&events_before_release).0,
        5,
        "事件回放峰值并发应为 5"
    );
    assert_eq!(
        events_before_release.events.len(),
        app.all_events(&pid).await.events.len()
    );

    // Release exactly one running task; the queued sixth must be claimed once.
    let running_task = before
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Running)
        .expect("运行中任务")
        .clone();
    let released_n = suffix_number(&running_task.title);
    let released_name = names[released_n - 1].clone();
    gate.release(&released_name);

    wait_for_file(&gate.ready_path(&queued_name), Duration::from_secs(20))
        .await
        .unwrap_or_else(|e| panic!("释放一个名额后第 6 个任务未启动：{e}"));

    let after_release = app
        .wait_state(
            &pid,
            "释放一个名额后第 6 个启动、其余 5 个运行",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Completed) == 1
                    && task_status_count(st, TaskStatus::Running) == 5
                    && task_status_count(st, TaskStatus::Queued) == 0
            },
        )
        .await;

    let released_after = task_by_title(&after_release, &running_task.title);
    assert_eq!(released_after.id, running_task.id);
    assert_eq!(released_after.status, TaskStatus::Completed);
    assert_eq!(released_after.attempt_count, 1);
    assert_eq!(released_after.attempts.len(), 1);
    let released_report = released_after.latest_report.as_ref().expect("释放任务报告");
    assert_eq!(released_report.status, ReportStatus::Completed);
    assert!(
        released_report
            .known
            .iter()
            .any(|k| k.contains(&format!("task-{released_n}-done"))),
        "释放任务应产出自己的输出：{:?}",
        released_report.known
    );

    let queued_after = task_by_title(&after_release, &queued_task.title);
    assert_eq!(queued_after.id, queued_task.id);
    assert_eq!(
        queued_after.status,
        TaskStatus::Running,
        "第 6 个任务应在释放名额后被 claim"
    );
    assert_eq!(queued_after.attempt_count, 1, "第 6 个任务只启动一次");
    assert_eq!(queued_after.attempts.len(), 1);
    assert_eq!(queued_after.attempts[0].id, queued_task.attempts[0].id);
    assert_eq!(queued_after.attempts[0].attempt_no, 1);
    assert_eq!(queued_after.attempts[0].status, AttemptStatus::Running);
    assert_eq!(
        queued_after.current_attempt_id.as_deref(),
        Some(queued_task.attempts[0].id.as_str()),
        "排队时创建的 attempt 被复用，而不是新建 attempt"
    );
    assert!(queued_after.attempts[0].started_at.is_some());
    let events_after_sixth_start = app.all_events(&pid).await;
    assert_eq!(
        start_events_for_task(&events_after_sixth_start, &queued_task.id).len(),
        1,
        "第 6 个任务只能有一条 task_started"
    );

    let events_mid = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events_mid, "task_started"),
        6,
        "只新增一次启动"
    );
    assert_unique_start_attempts(&events_mid, 6);
    assert_eq!(event_count(&events_mid, "task_finished"), 1);
    assert_eq!(event_count(&events_mid, "task_created"), 6);
    assert_eq!(event_count(&events_mid, "task_retried"), 0);
    let (peak_mid, balance_mid) = dispatch_balance(&events_mid);
    assert!(peak_mid <= WORKERS as i64, "并发峰值 {peak_mid} 超过 5");
    assert_eq!(peak_mid, 5, "5 个运行名额应全部被使用过");
    assert_eq!(balance_mid, 5, "释放一个后仍应有 5 个运行中的 attempt");
    assert_eq!(app.state.store.count_running_attempts().await.unwrap(), 5);
    assert!(
        events_mid
            .events
            .iter()
            .map(|e| e.seq)
            .collect::<Vec<_>>()
            .windows(2)
            .all(|w| w[0] < w[1]),
        "事件序号应严格递增"
    );

    // Release the remaining gates (including the newly started sixth); nothing
    // else is queued, so no further starts may occur.
    let remaining: Vec<String> = names
        .iter()
        .filter(|n| **n != released_name)
        .cloned()
        .collect();
    assert_eq!(remaining.len(), 5);
    gate.release_all(&remaining);

    let done = app
        .wait_state(
            &pid,
            "全部 6 个任务完成且报告被处理",
            Duration::from_secs(35),
            |st| {
                st.tasks.len() == 6
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.reports.len() == 6
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.snapshots.len() == 6
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    let mut before_ids: Vec<String> = before.tasks.iter().map(|t| t.id.clone()).collect();
    let mut done_ids: Vec<String> = done.tasks.iter().map(|t| t.id.clone()).collect();
    before_ids.sort();
    done_ids.sort();
    assert_eq!(done_ids, before_ids, "不应创建或替换任务");

    for task in &done.tasks {
        assert_eq!(task.status, TaskStatus::Completed, "任务 {}", task.title);
        assert_eq!(task.attempt_count, 1, "任务 {} 只应尝试一次", task.title);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].attempt_no, 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
        assert!(task.attempts[0].is_current);
        assert!(task.attempts[0].snapshot_id.is_some());
        let report = task.latest_report.as_ref().expect("完成报告");
        assert_eq!(report.status, ReportStatus::Completed);
        assert!(!report.late);
        assert!(report.processed_round.is_some(), "报告应被处理一次");
        let n = suffix_number(&task.title);
        assert!(
            report
                .known
                .iter()
                .any(|k| k.contains(&format!("task-{n}-done"))),
            "任务 {} 的报告应携带自己的输出：{:?}",
            task.title,
            report.known
        );
    }

    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 6);
    assert_eq!(
        event_count(&events, "task_started"),
        6,
        "6 个任务各启动一次，无重复"
    );
    assert_eq!(event_count(&events, "task_finished"), 6);
    assert_eq!(event_count(&events, "report_received"), 6);
    assert_eq!(event_count(&events, "snapshot_created"), 6);
    assert_eq!(event_count(&events, "task_retried"), 0);
    assert_eq!(event_count(&events, "task_suppressed"), 0);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_eq!(event_count(&events, "tasks_requeued"), 0);
    assert_unique_start_attempts(&events, 6);
    assert_every_attempt_started_once(&done, &events);
    let (peak, final_balance) = dispatch_balance(&events);
    assert_eq!(peak, 5, "全程并发峰值应为 5，不超过 max_workers");
    assert_eq!(final_balance, 0, "全部完成后运行名额应全部释放");

    app.shutdown().await;
}

// Small helper used only by the completion test to count distinct attempts
// among `task_started` events.
fn assert_unique_start_attempts(events: &EventsResponse, expected: usize) {
    let starts = events_of_kind(events, "task_started");
    assert_eq!(starts.len(), expected, "task_started 次数应为 {expected}");
    let task_ids: HashSet<&str> = starts
        .iter()
        .filter_map(|e| e.payload.get("task_id").and_then(|v| v.as_str()))
        .collect();
    let attempt_ids: HashSet<&str> = starts
        .iter()
        .filter_map(|e| e.payload.get("attempt_id").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        task_ids.len(),
        expected,
        "不同任务数应等于启动次数：{starts:?}"
    );
    assert_eq!(
        attempt_ids.len(),
        expected,
        "每个 attempt 只能被启动一次：{starts:?}"
    );
}

/// EC-12 (failure release): five gated tasks occupy all five slots; a sixth
/// task arrives through a new decision round and queues. One running shell
/// task fails with exit code 7; exactly one slot is released, the sixth starts
/// exactly once and nothing else is dispatched twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec12_failed_shell_releases_exactly_one_slot_and_sixth_starts_once() {
    let gate = Gate::new();
    let names = numbered_names("ec12-fail", 6);
    assert_eq!(names.len(), 6);

    // Five gated tasks from round 1; task 3 fails with exit code 7 once released.
    let specs: Vec<TaskSpec> = (1..=5)
        .map(|n| {
            let body = if n == 3 {
                "printf 'failing-task-stdout\\n'; exit 7".to_string()
            } else {
                format!("printf 'task-{n}-done\\n'")
            };
            gate.gated_spec(&format!("失败场景任务-{n}"), &names[n - 1], &body)
        })
        .collect();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(specs));

    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("失败任务释放并发名额").title("EC-12 失败释放"))
        .await;
    let pid = created.problem_id.clone();

    // All five workers are occupied by gated tasks.
    let ready = gate
        .wait_ready_count(&names[..5], 5, Duration::from_secs(20))
        .await;
    assert_eq!(ready.len(), 5);
    let before = app
        .wait_state(
            &pid,
            "5 个门控任务全部运行",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 5
                    && task_status_count(st, TaskStatus::Running) == 5
                    && task_status_count(st, TaskStatus::Queued) == 0
            },
        )
        .await;
    assert_eq!(before.reports.len(), 0);

    // While all five slots are busy, a new message triggers round 2 which
    // proposes the sixth task; it must stay queued.
    const MSG: &str = "继续：新增一个受控任务，排在当前运行任务之后";
    planner.push_plan(plan_with_tasks(vec![gate.gated_spec(
        "第6个到达的排队任务",
        &names[5],
        "printf 'sixth-task-done\\n'",
    )]));
    let with_message = app.message(&pid, MSG, false, false).await;
    assert!(
        with_message.messages.iter().any(|m| m.content == MSG),
        "人工消息应记录在题目中"
    );

    let queued_state = app
        .wait_state(
            &pid,
            "第 6 个任务到达并排队，5 个仍在运行",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Running) == 5
                    && task_status_count(st, TaskStatus::Queued) == 1
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.title == "第6个到达的排队任务" && t.status == TaskStatus::Queued)
            },
        )
        .await;
    let queued_task = task_by_title(&queued_state, "第6个到达的排队任务").clone();
    assert_eq!(queued_task.attempt_count, 1);
    assert_eq!(queued_task.attempts[0].status, AttemptStatus::Queued);
    assert_eq!(queued_task.attempts[0].started_at, None);
    assert!(
        !gate.ready_path(&names[5]).exists(),
        "排队中的第 6 个任务不得提前启动"
    );
    assert_eq!(planner.calls(), 2, "第 2 轮由消息触发");
    let contexts = planner.contexts();
    assert!(
        contexts[1]
            .new_messages
            .iter()
            .any(|m| m.content == MSG && m.role == "user"),
        "第 2 轮上下文应看到该消息：{:?}",
        contexts[1].new_messages
    );
    assert!(contexts[1].new_reports.is_empty());
    let events_queued = app.all_events(&pid).await;
    assert_eq!(event_count(&events_queued, "task_created"), 6);
    assert_eq!(
        event_count(&events_queued, "task_started"),
        5,
        "第 6 个尚未启动"
    );
    assert_unique_start_attempts(&events_queued, 5);

    // Release the failing task only: it fails, and exactly one slot frees up.
    let failing_task = task_by_title(&queued_state, "失败场景任务-3").clone();
    assert_eq!(failing_task.status, TaskStatus::Running);
    let failing_attempt_id = failing_task.attempts[0].id.clone();
    let failing_gate = names[2].clone();
    gate.release(&failing_gate);

    wait_for_file(&gate.ready_path(&names[5]), Duration::from_secs(20))
        .await
        .unwrap_or_else(|e| panic!("失败任务释放名额后第 6 个任务未启动：{e}"));

    let after_failure = app
        .wait_state(
            &pid,
            "失败任务收敛、第 6 个任务启动、恰好释放一个名额",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 6
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.id == failing_task.id && t.status == TaskStatus::Failed)
                    && st
                        .tasks
                        .iter()
                        .any(|t| t.id == queued_task.id && t.status == TaskStatus::Running)
                    && task_status_count(st, TaskStatus::Running) == 5
                    && task_status_count(st, TaskStatus::Queued) == 0
                    && task_status_count(st, TaskStatus::Failed) == 1
                    && st.reports.len() == 1
            },
        )
        .await;

    // Failing task: failed attempt + report, error explains exit code 7, output
    // and a snapshot are preserved.
    let failed = task_by_title(&after_failure, "失败场景任务-3");
    assert_eq!(failed.id, failing_task.id);
    assert_eq!(failed.status, TaskStatus::Failed);
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.attempts.len(), 1);
    assert_eq!(failed.attempts[0].id, failing_attempt_id);
    assert_eq!(failed.attempts[0].status, AttemptStatus::Failed);
    let failed_report = report_by_attempt(&after_failure, &failing_attempt_id).expect("失败报告");
    assert_eq!(failed_report.status, ReportStatus::Failed);
    assert!(!failed_report.late);
    let failed_err = failed_report.error.clone().unwrap_or_default();
    assert!(
        failed_err.contains("退出码") && failed_err.contains('7'),
        "失败报告应明确退出码 7：{failed_err}"
    );
    assert!(
        failed_report
            .known
            .iter()
            .any(|k| k.contains("failing-task-stdout")),
        "失败任务仍应保留已产生的 stdout：{:?}",
        failed_report.known
    );
    assert!(
        failed_report.snapshot_id.is_some(),
        "失败 attempt 也应保留快照"
    );
    assert_eq!(after_failure.snapshots.len(), 1);

    // Sixth task: starts once, reusing the attempt created while queued.
    let sixth = task_by_title(&after_failure, &queued_task.title);
    assert_eq!(sixth.id, queued_task.id);
    assert_eq!(sixth.status, TaskStatus::Running);
    assert_eq!(sixth.attempt_count, 1, "第 6 个任务只启动一次");
    assert_eq!(sixth.attempts.len(), 1);
    assert_eq!(sixth.attempts[0].id, queued_task.attempts[0].id);
    assert_eq!(sixth.attempts[0].status, AttemptStatus::Running);
    assert!(sixth.attempts[0].started_at.is_some());
    assert_eq!(
        sixth.current_attempt_id.as_deref(),
        Some(queued_task.attempts[0].id.as_str())
    );

    // Event ordering: exactly 5 starts existed before the failing finish, and
    // the sixth start comes strictly after it — one finish released one slot.
    let events = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events, "task_started"),
        6,
        "失败后只新增一次启动"
    );
    assert_eq!(event_count(&events, "task_finished"), 1);
    assert_eq!(event_count(&events, "task_created"), 6);
    assert_eq!(event_count(&events, "task_retried"), 0);
    assert_eq!(event_count(&events, "task_suppressed"), 0);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_unique_start_attempts(&events, 6);
    assert_every_attempt_started_once(&after_failure, &events);

    let failed_finish_seq = finish_events_for_task(&events, &failing_task.id)
        .first()
        .expect("失败任务 task_finished")
        .seq;
    let starts_before_failure = events_of_kind(&events, "task_started")
        .iter()
        .filter(|e| e.seq < failed_finish_seq)
        .count();
    assert_eq!(
        starts_before_failure, 5,
        "失败前只应有 5 个启动（含失败任务，第 6 个必须排队）"
    );
    let sixth_start = start_events_for_task(&events, &queued_task.id);
    assert_eq!(sixth_start.len(), 1, "第 6 个任务只启动一次");
    assert!(
        sixth_start[0].seq > failed_finish_seq,
        "第 6 个任务必须在失败释放名额之后才启动"
    );
    assert_eq!(
        start_events_for_task(&events, &failing_task.id).len(),
        1,
        "失败任务只启动一次，不会自动重试"
    );
    assert_eq!(
        finish_events_for_task(&events, &failing_task.id).len(),
        1,
        "失败任务只产生一条结束事件"
    );
    let (peak_mid, balance_mid) = dispatch_balance(&events);
    assert_eq!(peak_mid, 5, "失败释放期间并发峰值不超过 5");
    assert_eq!(balance_mid, 5, "4 个旧任务 + 第 6 个任务运行中");
    assert_eq!(
        app.state.store.count_running_attempts().await.unwrap(),
        5,
        "释放一个名额后仍应恰好有 5 个 running attempt"
    );

    // Release everything else; the failed task must stay failed (no retry) and
    // the remaining five complete normally.
    let remaining: Vec<String> = names
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 2)
        .map(|(_, n)| n.clone())
        .collect();
    assert_eq!(remaining.len(), 5);
    gate.release_all(&remaining);

    let done = app
        .wait_state(
            &pid,
            "失败任务保持失败，其余 5 个完成任务且报告被处理",
            Duration::from_secs(35),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Completed) == 5
                    && task_status_count(st, TaskStatus::Failed) == 1
                    && st.reports.len() == 6
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.snapshots.len() == 6
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await;

    // Task identity stable; attempt counts untouched.
    let mut queued_ids: Vec<String> = queued_state.tasks.iter().map(|t| t.id.clone()).collect();
    queued_ids.sort();
    let mut done_ids: Vec<String> = done.tasks.iter().map(|t| t.id.clone()).collect();
    done_ids.sort();
    assert_eq!(done_ids, queued_ids, "不应新增或替换任务");

    let failed_final = task_by_title(&done, "失败场景任务-3");
    assert_eq!(failed_final.status, TaskStatus::Failed);
    assert_eq!(failed_final.attempt_count, 1);
    assert_eq!(failed_final.attempts.len(), 1);
    let failed_report_final =
        report_by_attempt(&done, &failing_attempt_id).expect("失败报告仍可查");
    assert_eq!(failed_report_final.status, ReportStatus::Failed);
    assert_eq!(
        failed_report_final.error.clone().unwrap_or_default(),
        failed_err,
        "失败原因应保持不变"
    );

    for task in done
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Completed)
    {
        assert_eq!(task.attempt_count, 1, "任务 {} 只应尝试一次", task.title);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
        let report = task.latest_report.as_ref().expect("完成报告");
        assert_eq!(report.status, ReportStatus::Completed);
        assert!(report.processed_round.is_some());
        if task.title == queued_task.title {
            assert!(
                report.known.iter().any(|k| k.contains("sixth-task-done")),
                "第 6 个任务的报告应包含自己的输出：{:?}",
                report.known
            );
        }
    }

    let events_final = app.all_events(&pid).await;
    assert_eq!(event_count(&events_final, "task_created"), 6);
    assert_eq!(event_count(&events_final, "task_started"), 6);
    assert_eq!(event_count(&events_final, "task_finished"), 6);
    assert_eq!(event_count(&events_final, "report_received"), 6);
    assert_eq!(event_count(&events_final, "snapshot_created"), 6);
    assert_eq!(
        event_count(&events_final, "task_retried"),
        0,
        "失败不得自动重试"
    );
    assert_eq!(event_count(&events_final, "task_cancelled"), 0);
    assert_eq!(event_count(&events_final, "tasks_requeued"), 0);
    assert_unique_start_attempts(&events_final, 6);
    assert_every_attempt_started_once(&done, &events_final);
    let (peak, final_balance) = dispatch_balance(&events_final);
    assert_eq!(peak, 5, "全程并发峰值应为 5");
    assert_eq!(final_balance, 0, "全部结束后运行名额应归零");
    assert_eq!(done.tasks.iter().map(|t| t.attempt_count).sum::<i64>(), 6);

    // Stable while idle.
    let calls_final = planner.calls();
    quiet_ms(700).await;
    assert_eq!(planner.calls(), calls_final);
    let settled = app.get_state(&pid).await;
    assert_eq!(task_status_count(&settled, TaskStatus::Failed), 1);
    assert_eq!(task_status_count(&settled, TaskStatus::Completed), 5);
    assert_eq!(settled.reports.len(), 6);

    app.shutdown().await;
}

/// EC-12 (missing-material release): four gated tasks occupy four slots while
/// two tasks need a missing attachment. The missing-material attempts end in
/// `waiting_material` and release their slots, letting all six tasks be
/// claimed without ever exceeding five concurrent runs and without any attempt
/// starting twice. After the attachment is supplied, only the two affected
/// tasks are re-run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ec12_missing_material_wait_releases_slots_without_duplicate_starts() {
    const NEEDED: &str = "needs.txt";
    const NEEDED_CONTENT: &str = "shared material for both waiting tasks\n";

    let gate = Gate::new();
    let gated_names = numbered_names("ec12-miss", 4);
    assert_eq!(gated_names.len(), 4);

    let mut specs: Vec<TaskSpec> = Vec::new();
    // Four gated tasks that keep their worker slots until released.
    for (i, name) in gated_names.iter().enumerate() {
        let n = i + 1;
        specs.push(gate.gated_spec(
            &format!("门控任务-{n}"),
            name,
            &format!("printf 'gated-{n}-done\\n'"),
        ));
    }
    // Two tasks that immediately wait for the same missing attachment.
    for n in 1..=2 {
        specs.push(shell_spec_req(
            &format!("缺件等待任务-{n}"),
            &format!("cat needs.txt; printf 'missing-task-{n}-done\\n'"),
            vec![req(NEEDED)],
        ));
    }
    assert_eq!(specs.len(), 6, "首轮计划 6 个不同任务");

    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(specs));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(CreateReq::new("缺件等待释放并发名额").title("EC-12 缺件释放"))
        .await;
    let pid = created.problem_id.clone();

    // All four gated tasks run; both missing-material tasks are waiting. Their
    // waiting reports are suppressed, so no model round was spent on them.
    let ready = gate
        .wait_ready_count(&gated_names, 4, Duration::from_secs(20))
        .await;
    assert_eq!(ready.len(), 4);
    let waiting = app
        .wait_state(
            &pid,
            "4 个门控运行、2 个缺件等待、6 个任务均已启动",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Running) == 4
                    && task_status_count(st, TaskStatus::WaitingMaterial) == 2
                    && task_status_count(st, TaskStatus::Queued) == 0
                    && st.reports.len() == 2
                    && report_status_count(st, ReportStatus::WaitingMaterial) == 2
                    && st
                        .reports
                        .iter()
                        .filter(|r| r.status == ReportStatus::WaitingMaterial)
                        .all(|r| r.processed_round == Some(0))
                    && st.snapshots.len() == 2
                    && st.missing_materials.len() == 1
                    && st.missing_materials[0].task_ids.len() == 2
                    && st.problem.status == ProblemStatus::Running
                    && st.usage.workflow_calls == 1
            },
        )
        .await;
    assert_eq!(planner.calls(), 1, "缺件等待不应触发模型调用");

    let waiting_tasks: Vec<TaskView> = waiting
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::WaitingMaterial)
        .cloned()
        .collect();
    assert_eq!(waiting_tasks.len(), 2);
    let mut waiting_task_ids: Vec<String> = waiting_tasks.iter().map(|t| t.id.clone()).collect();
    waiting_task_ids.sort();
    let mut initial_task_ids: Vec<String> = waiting.tasks.iter().map(|t| t.id.clone()).collect();
    initial_task_ids.sort();

    // Missing-material attempts: one attempt each, blocker names needs.txt,
    // waiting report kept with a snapshot; slots are not held.
    for task in &waiting_tasks {
        assert_eq!(task.status, TaskStatus::WaitingMaterial);
        assert_eq!(task.attempt_count, 1);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::WaitingMaterial);
        assert!(task.attempts[0].material_versions.is_empty());
        let report = task.latest_report.as_ref().expect("缺件报告");
        assert_eq!(report.status, ReportStatus::WaitingMaterial);
        assert!(!report.late);
        assert_eq!(
            report.processed_round,
            Some(0),
            "缺件报告应被抑制，不进入模型轮"
        );
        assert!(report.snapshot_id.is_some());
        assert!(
            report
                .blockers
                .iter()
                .any(|b| { b.code == "missing_material" && b.name.as_deref() == Some(NEEDED) }),
            "缺件原因应明确：{:?}",
            report.blockers
        );
    }
    let group = &waiting.missing_materials[0];
    assert_eq!(group.name, NEEDED);
    assert_eq!(group.expected_sha256, None);
    let mut grouped_tasks = group.task_ids.clone();
    grouped_tasks.sort();
    assert_eq!(grouped_tasks, waiting_task_ids);
    assert_eq!(group.task_ids.len(), 2);
    assert_eq!(group.report_ids.len(), 2);
    assert!(group.message.contains(NEEDED));
    assert_eq!(
        app.state.store.count_running_attempts().await.unwrap(),
        4,
        "缺件等待后只占用 4 个运行名额"
    );

    // Event replay: six starts, two waiting finishes; the peak never exceeded
    // five, and the last task could only start after a missing attempt released
    // its slot (only four gated tasks exist, so at least one of the first five
    // starts was a missing-material task).
    let events = app.all_events(&pid).await;
    assert_eq!(event_count(&events, "task_created"), 6);
    assert_eq!(
        event_count(&events, "task_started"),
        6,
        "6 个任务各启动一次"
    );
    assert_eq!(
        event_count(&events, "task_finished"),
        2,
        "两个缺件任务结束等待"
    );
    assert_eq!(event_count(&events, "task_retried"), 0);
    assert_eq!(event_count(&events, "task_requeued"), 0);
    assert_eq!(event_count(&events, "tasks_requeued"), 0);
    assert_eq!(event_count(&events, "task_cancelled"), 0);
    assert_unique_start_attempts(&events, 6);
    assert_every_attempt_started_once(&waiting, &events);
    let (peak, balance) = dispatch_balance(&events);
    assert!(
        peak <= WORKERS as i64,
        "并发峰值 {peak} 超过 max_workers={WORKERS}"
    );
    assert_eq!(balance, 4, "4 个门控任务仍在运行，2 个缺件任务已释放名额");
    let waiting_fins = events_of_kind(&events, "task_finished");
    assert!(
        waiting_fins.iter().all(|e| {
            e.payload.get("status").and_then(|v| v.as_str()) == Some("waiting_material")
        }),
        "这一阶段的结束事件都应是缺件等待：{waiting_fins:?}"
    );
    let first_finish_seq = waiting_fins.iter().map(|e| e.seq).min().unwrap();
    let last_start_seq = events_of_kind(&events, "task_started")
        .iter()
        .map(|e| e.seq)
        .max()
        .unwrap();
    assert!(
        last_start_seq > first_finish_seq,
        "第 6 个任务必须在缺件等待释放名额之后才启动（finish={first_finish_seq}, start={last_start_seq}）"
    );
    // Before the last start, at most 5 starts could have happened.
    let starts_before_release = events_of_kind(&events, "task_started")
        .iter()
        .filter(|e| e.seq < first_finish_seq)
        .count();
    assert!(
        starts_before_release <= 5,
        "缺件完成前不应有超过 5 个启动：{starts_before_release}"
    );

    // Release the four gates; they complete, while the two missing tasks wait.
    gate.release_all(&gated_names);
    let settled = app
        .wait_state(
            &pid,
            "门控任务完成，2 个缺件任务等待人工补充",
            Duration::from_secs(35),
            |st| {
                st.tasks.len() == 6
                    && task_status_count(st, TaskStatus::Completed) == 4
                    && task_status_count(st, TaskStatus::WaitingMaterial) == 2
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st
                        .problem
                        .waiting_reason
                        .as_ref()
                        .map(|w| w.code == WaitingCode::MissingMaterial)
                        .unwrap_or(false)
                    && st.reports.len() == 6
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.snapshots.len() == 6
                    && st.missing_materials.len() == 1
                    && st.missing_materials[0].task_ids.len() == 2
            },
        )
        .await;
    let calls_after_settle = planner.calls();
    assert!(
        (2..=5).contains(&calls_after_settle),
        "初始 1 轮 + 4 个门控报告触发的 1..=4 轮，实际 {calls_after_settle}"
    );
    let settled_contexts = planner.contexts();
    for ctx in settled_contexts.iter().skip(1) {
        assert!(
            !ctx.new_reports.is_empty(),
            "门控完成后的决策轮必须由完成报告驱动：reason={}",
            ctx.planning_reason
        );
        assert!(
            ctx.new_reports
                .iter()
                .all(|r| r.status == ReportStatus::Completed),
            "等待缺件报告不得进入模型上下文：{:?}",
            ctx.new_reports
                .iter()
                .map(|r| (r.id.clone(), r.status))
                .collect::<Vec<_>>()
        );
    }
    assert_eq!(task_status_count(&settled, TaskStatus::Running), 0);
    assert_eq!(task_status_count(&settled, TaskStatus::Queued), 0);
    assert_eq!(
        app.state.store.count_running_attempts().await.unwrap(),
        0,
        "等待补充时不应占用运行名额"
    );
    let calls_before_upload = planner.calls();
    let event_len_before_upload = app.all_events(&pid).await.events.len();
    let last_seq_before_upload = settled.last_event_seq;
    quiet_ms(700).await;
    assert_eq!(
        planner.calls(),
        calls_before_upload,
        "等待补充期间模型调用数不变"
    );
    assert_eq!(
        app.all_events(&pid).await.events.len(),
        event_len_before_upload
    );

    // Supply the missing attachment: only the two waiting tasks are requeued
    // and complete; the four completed tasks are not re-run.
    let uploaded = app
        .upload(
            &pid,
            UploadReq::new()
                .text(NEEDED, NEEDED_CONTENT)
                .request_id("ec12-upload-needs"),
        )
        .await;
    assert_eq!(uploaded.materials.len(), 1);
    let material_id = uploaded.materials[0].id.clone();
    assert_eq!(
        uploaded.materials[0].sha256,
        sha256_hex(NEEDED_CONTENT.as_bytes())
    );

    let done = app
        .wait_state(
            &pid,
            "补交附件后只重排缺件任务并全部完成",
            Duration::from_secs(35),
            |st| {
                st.tasks.len() == 6
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.problem.status == ProblemStatus::WaitingUser
                    && st.missing_materials.is_empty()
                    && st.reports.len() == 8
                    && st.reports.iter().all(|r| r.processed_round.is_some())
                    && st.snapshots.len() == 8
            },
        )
        .await;
    assert!(done.missing_materials.is_empty());
    assert_eq!(done.tasks.len(), 6);
    assert_eq!(done.reports.len(), 8, "6 初始 + 2 重排完成报告");
    assert_eq!(done.snapshots.len(), 8);
    let mut final_task_ids: Vec<String> = done.tasks.iter().map(|t| t.id.clone()).collect();
    final_task_ids.sort();
    assert_eq!(final_task_ids, initial_task_ids, "补交后不应新建任务");

    // Gated tasks keep their single attempt; the two missing tasks gained one
    // new attempt each using the uploaded material version.
    for task in done
        .tasks
        .iter()
        .filter(|t| t.title.starts_with("门控任务-"))
    {
        assert_eq!(task.attempt_count, 1, "门控任务 {} 不应被重排", task.title);
        assert_eq!(task.attempts.len(), 1);
        assert_eq!(task.attempts[0].status, AttemptStatus::Completed);
        let n = suffix_number(&task.title);
        let report = task.latest_report.as_ref().expect("门控任务报告");
        assert!(
            report
                .known
                .iter()
                .any(|k| k.contains(&format!("gated-{n}-done"))),
            "门控任务报告应保留自己的输出：{:?}",
            report.known
        );
    }
    for task in &waiting_tasks {
        let after = task_by_title(&done, &task.title);
        assert_eq!(after.id, task.id);
        assert_eq!(after.status, TaskStatus::Completed);
        assert_eq!(after.attempt_count, 2, "{} 只应新增一次尝试", task.title);
        assert_eq!(after.attempts.len(), 2);
        let first = after
            .attempts
            .iter()
            .find(|a| a.attempt_no == 1)
            .expect("缺件 attempt");
        let second = after
            .attempts
            .iter()
            .find(|a| a.attempt_no == 2)
            .expect("补交后 attempt");
        assert_eq!(first.id, task.attempts[0].id);
        assert_eq!(first.status, AttemptStatus::WaitingMaterial);
        assert_eq!(second.status, AttemptStatus::Completed);
        assert!(second.is_current);
        assert_eq!(
            after.current_attempt_id.as_deref(),
            Some(second.id.as_str())
        );
        assert_eq!(
            second.material_versions,
            vec![material_id.clone()],
            "补交后的 attempt 必须使用新上传的材料版本"
        );
        let old_report = report_by_attempt(&done, &first.id).expect("旧等待报告应保留");
        assert_eq!(old_report.status, ReportStatus::WaitingMaterial);
        assert_eq!(old_report.processed_round, Some(0));
        assert!(old_report.snapshot_id.is_some());
        let new_report = report_by_attempt(&done, &second.id).expect("重排完成报告");
        assert_eq!(new_report.status, ReportStatus::Completed);
        assert!(!new_report.late);
        assert!(new_report.processed_round.is_some());
        let n = suffix_number(&after.title);
        assert!(
            new_report
                .known
                .iter()
                .any(|k| k.contains(&format!("missing-task-{n}-done"))),
            "重排报告应包含任务输出：{:?}",
            new_report.known
        );
        let workspace = app.data_dir().join(&second.workspace_path);
        assert_eq!(
            read_to_string(&workspace.join(NEEDED)),
            NEEDED_CONTENT,
            "重排工作区应包含补交内容"
        );
    }

    // Event accounting after recovery: 6 initial starts + 2 re-runs, exactly once
    // per attempt; no retries/cancellations; peak concurrency never above 5.
    let events_final = app.all_events(&pid).await;
    assert_eq!(
        event_count(&events_final, "task_created"),
        6,
        "不应新建任务"
    );
    assert_eq!(
        event_count(&events_final, "task_started"),
        8,
        "6 初始 + 2 重排"
    );
    assert_eq!(event_count(&events_final, "task_finished"), 8);
    assert_eq!(event_count(&events_final, "report_received"), 8);
    assert_eq!(event_count(&events_final, "snapshot_created"), 8);
    assert_eq!(event_count(&events_final, "tasks_requeued"), 1);
    assert_eq!(event_count(&events_final, "task_requeued"), 2);
    assert_eq!(event_count(&events_final, "task_retried"), 0);
    assert_eq!(event_count(&events_final, "task_cancelled"), 0);
    // Two tasks were re-run, so there are 8 starts over 6 distinct tasks; the
    // per-attempt uniqueness is asserted below by
    // `assert_every_attempt_started_once` (a task may start once per attempt).
    assert_eq!(
        events_final
            .events
            .iter()
            .filter(|e| e.kind == "task_started" && e.seq > last_seq_before_upload)
            .count(),
        2,
        "补交后只应有两次新的启动"
    );
    let requeued = events_of_kind(&events_final, "tasks_requeued");
    let mut requeued_ids: Vec<String> = requeued[0]
        .payload
        .get("task_ids")
        .and_then(|v| v.as_array())
        .expect("tasks_requeued.task_ids")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    requeued_ids.sort();
    assert_eq!(requeued_ids, waiting_task_ids, "只应重排两项缺件任务");
    assert_every_attempt_started_once(&done, &events_final);
    let (peak_final, final_balance) = dispatch_balance(&events_final);
    assert!(
        peak_final <= WORKERS as i64,
        "全程并发峰值 {peak_final} 不得超过 {WORKERS}"
    );
    let missing_starts: Vec<&EventView> = events_of_kind(&events_final, "task_started")
        .into_iter()
        .filter(|e| {
            waiting_task_ids
                .iter()
                .any(|id| e.payload.get("task_id").and_then(|v| v.as_str()) == Some(id.as_str()))
        })
        .collect();
    assert_eq!(
        missing_starts.len(),
        4,
        "两个缺件任务各启动两次（等待 + 重排）"
    );
    assert_eq!(final_balance, 0, "全部完成后运行名额归零");

    // Post-upload rounds are driven by completed reports only; the waiting
    // reports were suppressed and never reached the planner.
    let contexts = planner.contexts();
    assert!(
        contexts.len() > calls_before_upload,
        "重排完成应触发报告驱动轮"
    );
    for ctx in contexts.iter().skip(calls_before_upload) {
        assert!(
            !ctx.new_reports.is_empty(),
            "重排后的决策轮应由完成报告驱动：reason={}",
            ctx.planning_reason
        );
        assert!(
            ctx.new_reports
                .iter()
                .all(|r| r.status == ReportStatus::Completed),
            "等待缺件报告不得进入模型上下文：{:?}",
            ctx.new_reports
                .iter()
                .map(|r| (r.id.clone(), r.status))
                .collect::<Vec<_>>()
        );
    }
    assert!(
        planner.calls() <= calls_before_upload + 2,
        "最多两轮报告驱动决策，实际 {}",
        planner.calls()
    );

    // Stable while idle.
    let calls_final = planner.calls();
    quiet_ms(700).await;
    assert_eq!(planner.calls(), calls_final);
    let final_state = app.get_state(&pid).await;
    assert_eq!(final_state.problem.status, ProblemStatus::WaitingUser);
    assert_eq!(
        final_state
            .tasks
            .iter()
            .map(|t| t.attempt_count)
            .sum::<i64>(),
        8
    );
    assert_eq!(final_state.reports.len(), 8);

    app.shutdown().await;
}
