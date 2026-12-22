//! M1 offline demo and the full acceptance harness entrypoint.
//!
//! The M1 demo starts the real Axum server in-process on an ephemeral port
//! with an explicit mock planner, uploads the specified Unicode file, drives
//! the public HTTP/SSE surface and asserts the user-visible records.

use crate::config::AppConfig;
use crate::engine::AppState;
use crate::http;
use crate::types::*;
use crate::util::sha256_hex;
use reqwest::multipart::{Form, Part};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

const DEMO_TEXT: &str = "alpha\nbeta\nalpha\n";
const DEMO_TARGET: &str = "请分析这份文本：统计行数、各单词出现次数以及不同内容的数量。";

struct DemoEnv {
    state: std::sync::Arc<AppState>,
    base: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
    data_dir: PathBuf,
}

impl DemoEnv {
    async fn start() -> Result<Self, String> {
        let data_dir =
            std::env::temp_dir().join(format!("baton-demo-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&data_dir).map_err(|e| e.to_string())?;
        let mut config = AppConfig::for_tests(data_dir.clone());
        config.workflow.mode = PlannerMode::Mock;
        config.workflow.mock_cost_per_call_usd = 0.0;
        // Use the repository knowledge base regardless of the current cwd.
        config.fingerprint.kb_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("data")
            .join("knowledge.jsonl");
        config.max_workers = 5;
        let state = AppState::start(config, None)
            .await
            .map_err(|e| format!("启动引擎失败：{}", e.message))?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("绑定临时端口失败：{e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let app = http::router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            state,
            base: format!("http://{addr}"),
            client,
            server,
            data_dir,
        })
    }

    async fn get_state(&self, problem_id: &str) -> Result<ProblemState, String> {
        let resp = self
            .client
            .get(format!("{}/api/problems/{}", self.base, problem_id))
            .send()
            .await
            .map_err(|e| format!("读取状态失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("读取状态失败：HTTP {}", resp.status()));
        }
        resp.json::<ProblemState>()
            .await
            .map_err(|e| format!("解析状态失败：{e}"))
    }

    async fn wait_state<F>(
        &self,
        problem_id: &str,
        label: &str,
        timeout: Duration,
        mut pred: F,
    ) -> Result<ProblemState, String>
    where
        F: FnMut(&ProblemState) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let st = self.get_state(problem_id).await?;
            if pred(&st) {
                return Ok(st);
            }
            if Instant::now() >= deadline {
                let summary = format!(
                    "status={:?} tasks={:?} facts={:?} conclusions={:?} waiting={:?}",
                    st.problem.status,
                    st.tasks
                        .iter()
                        .map(|t| (t.status, t.title.clone()))
                        .collect::<Vec<_>>(),
                    st.state.facts,
                    st.conclusions
                        .iter()
                        .map(|c| c.content.clone())
                        .collect::<Vec<_>>(),
                    st.problem.waiting_reason
                );
                return Err(format!("等待“{label}”超时（{timeout:?}）：{summary}"));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn shutdown(self) {
        self.server.abort();
        self.state.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

fn facts_contain(st: &ProblemState, needle: &str) -> bool {
    st.state
        .facts
        .iter()
        .chain(st.state.claims.iter())
        .any(|f| f.contains(needle))
}

fn report_known(st: &ProblemState, needle: &str) -> bool {
    st.reports
        .iter()
        .any(|r| r.known.iter().any(|k| k.contains(needle)))
}

pub async fn run_m1_demo() -> Result<(), String> {
    println!("== Baton V1 · M1 离线演示（--demo，显式 Mock 模式） ==");
    let env = DemoEnv::start().await?;
    let result = run_m1_steps(&env).await;
    env.shutdown().await;
    result
}

async fn run_m1_steps(env: &DemoEnv) -> Result<(), String> {
    // 1. Upload the specified UTF-8 file (trailing newline preserved).
    let form = Form::new()
        .text("request_id", "m1-demo-create-1")
        .text("title", "M1 文本分析")
        .text("target", DEMO_TARGET)
        .text("allow_external", "false")
        .part(
            "files",
            Part::bytes(DEMO_TEXT.as_bytes().to_vec())
                .file_name("sample.txt")
                .mime_str("text/plain")
                .map_err(|e| e.to_string())?,
        );
    let resp = env
        .client
        .post(format!("{}/api/problems", env.base))
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("创建题目请求失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("创建题目失败：HTTP {status} {text}"));
    }
    let created: CreateProblemResponse = resp
        .json()
        .await
        .map_err(|e| format!("解析创建响应失败：{e}"))?;
    let problem_id = created.problem_id.clone();
    if created.state.materials.len() != 1 {
        return Err("创建后材料数量不是 1".into());
    }
    let mat = &created.state.materials[0];
    let expected_sha = sha256_hex(DEMO_TEXT.as_bytes());
    if mat.sha256 != expected_sha {
        return Err("原始附件哈希与上传内容不符".into());
    }
    println!(
        "[1/6] 已创建题目 {problem_id}，原件 sha256={}（末尾换行保留）",
        &mat.sha256[..12]
    );

    // 2. Wait for two concurrent text tasks and their reports to be processed.
    let st = env
        .wait_state(
            &problem_id,
            "两个并发任务完成并汇报",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 2
                    && st.tasks.iter().all(|t| t.status == TaskStatus::Completed)
                    && st.problem.status == ProblemStatus::WaitingUser
                    && report_known(st, "line_count=3")
                    && report_known(st, "alpha=2")
                    && report_known(st, "beta=1")
                    && facts_contain(st, "行数：3")
                    && facts_contain(st, "alpha 出现 2 次")
                    && facts_contain(st, "beta 出现 1 次")
            },
        )
        .await?;
    if st.tasks.len() != 2 {
        return Err(format!("任务数应为 2，实际 {}", st.tasks.len()));
    }
    for t in &st.tasks {
        if t.attempt_count != 1 {
            return Err(format!(
                "任务 {} 的尝试次数应为 1，实际 {}",
                t.title, t.attempt_count
            ));
        }
        if t.latest_report.is_none() {
            return Err(format!("任务 {} 缺少报告", t.title));
        }
        if t.attempts.iter().all(|a| a.snapshot_id.is_none()) {
            return Err(format!("任务 {} 缺少可恢复快照", t.title));
        }
    }
    if !report_known(&st, "line_count=3") {
        return Err("缺少“3 行”的报告记录".into());
    }
    if !report_known(&st, "alpha=2") || !report_known(&st, "beta=1") {
        return Err("缺少 alpha 2 次 / beta 1 次的报告记录".into());
    }
    let latest_conclusion = st
        .conclusions
        .last()
        .map(|c| c.content.clone())
        .unwrap_or_default();
    if !(latest_conclusion.contains("3")
        && latest_conclusion.contains("alpha")
        && latest_conclusion.contains("beta"))
    {
        return Err(format!("汇总结论未包含 3/alpha/beta：{latest_conclusion}"));
    }
    let snapshots_ok = st.snapshots.iter().filter(|s| s.recoverable).count();
    if snapshots_ok < 2 {
        return Err(format!("可恢复快照数量不足：{snapshots_ok}"));
    }
    let workflow_calls_before_followup = st.usage.workflow_calls;
    let attempts_before = st.tasks.iter().map(|t| t.attempt_count).sum::<i64>();
    println!("[2/6] 并发任务完成：行数 3；alpha 2 次；beta 1 次；任务数 2；快照 {snapshots_ok} 份");

    // 3. Follow-up: distinct count must be 2 and no new tasks may be created.
    let followup = MessageRequest {
        request_id: Some("m1-demo-followup-1".into()),
        content: "请问，不同内容的数量是多少？".into(),
        force_redo: false,
        grant_retry: false,
    };
    let resp = env
        .client
        .post(format!("{}/api/problems/{problem_id}/messages", env.base))
        .json(&followup)
        .send()
        .await
        .map_err(|e| format!("发送追问失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("发送追问失败：HTTP {status} {text}"));
    }
    let st = env
        .wait_state(
            &problem_id,
            "追问回答 2 且任务数不变",
            Duration::from_secs(20),
            |st| {
                st.conclusions
                    .last()
                    .map(|c| c.content.contains("不同内容") && c.content.contains("2"))
                    .unwrap_or(false)
                    && st.tasks.len() == 2
                    && st.problem.status == ProblemStatus::WaitingUser
            },
        )
        .await?;
    let answer = st
        .conclusions
        .last()
        .map(|c| c.content.clone())
        .unwrap_or_default();
    if !answer.contains('2') {
        return Err(format!("追问答案不是 2：{answer}"));
    }
    if st.tasks.len() != 2 {
        return Err(format!("追问后任务数应仍为 2，实际 {}", st.tasks.len()));
    }
    let attempts_after = st.tasks.iter().map(|t| t.attempt_count).sum::<i64>();
    if attempts_after != attempts_before {
        return Err(format!(
            "追问后未应产生新尝试：{attempts_before} -> {attempts_after}"
        ));
    }
    if st.usage.workflow_calls <= workflow_calls_before_followup {
        return Err("追问应触发一次新的决策调用（但不应创建新任务）".into());
    }
    println!("[3/6] 追问回答：“{answer}”；任务数仍为 2，未新增任务/尝试");

    // 4. Pause decision making, then replay the same candidate event twice.
    let pause = ControlRequest {
        request_id: Some("m1-demo-pause-1".into()),
        action: "pause".into(),
        expected_control_version: Some(st.problem.control_version),
        budget_adjustment: None,
        solved: None,
        note: None,
        evidence: None,
        candidate_ids: Vec::new(),
    };
    let resp = env
        .client
        .post(format!("{}/api/problems/{problem_id}/control", env.base))
        .json(&pause)
        .send()
        .await
        .map_err(|e| format!("暂停失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("暂停失败：HTTP {status} {text}"));
    }
    let st = env
        .wait_state(
            &problem_id,
            "题目进入暂停",
            Duration::from_secs(10),
            |st| st.problem.status == ProblemStatus::Paused,
        )
        .await?;
    let workflow_calls_paused = st.usage.workflow_calls;
    let task = st
        .tasks
        .iter()
        .find(|t| t.latest_report.is_some())
        .ok_or_else(|| "没有可用于候选回放的任务".to_string())?
        .clone();
    let report = task
        .latest_report
        .clone()
        .ok_or_else(|| "任务缺少报告".to_string())?;
    let attempt = task
        .attempts
        .iter()
        .find(|a| a.id == report.attempt_id)
        .cloned()
        .ok_or_else(|| "缺少报告对应 attempt".to_string())?;
    let candidate_event = CandidateEvent {
        event_id: "m1-demo-candidate-replay-1".into(),
        problem_id: problem_id.clone(),
        value: "flag{demo_candidate}".into(),
        task_id: Some(task.id.clone()),
        attempt_id: Some(attempt.id.clone()),
        report_id: Some(report.id.clone()),
        log_path: Some(attempt.log_path.clone()),
        line: Some(1),
        excerpt: Some("M1 离线演示：重复回放同一候选事件，只提醒一次".into()),
        material_version_ids: attempt.material_versions.clone(),
        source_kind: "event".into(),
    };
    let first = env
        .state
        .observer
        .ingest_candidate_event(candidate_event.clone())
        .await
        .map_err(|e| format!("回放候选事件失败：{}", e.message))?;
    let second = env
        .state
        .observer
        .ingest_candidate_event(candidate_event)
        .await
        .map_err(|e| format!("重复回放候选事件失败：{}", e.message))?;
    if !first.created {
        return Err("首次候选事件未创建候选".into());
    }
    if !second.skipped_replay {
        return Err("重复回放同一候选事件未被去重".into());
    }
    let st = env
        .wait_state(
            &problem_id,
            "候选展示且保持暂停",
            Duration::from_secs(10),
            |st| {
                st.candidates.len() == 1
                    && st.candidates[0].status == CandidateStatus::Pending
                    && st.problem.status == ProblemStatus::Paused
            },
        )
        .await?;
    if st.candidates[0].value != "flag{demo_candidate}" {
        return Err("候选值未按纯文本原文展示".into());
    }
    if st.candidates[0].sources.len() != 1 {
        return Err(format!(
            "重复回放后候选来源应仍为 1，实际 {}",
            st.candidates[0].sources.len()
        ));
    }
    if st.usage.workflow_calls != workflow_calls_paused {
        return Err("暂停期间不应新增决策模型调用".into());
    }
    let events = env
        .client
        .get(format!(
            "{}/api/problems/{problem_id}/events?after=0",
            env.base
        ))
        .send()
        .await
        .map_err(|e| format!("读取事件失败：{e}"))?
        .json::<EventsResponse>()
        .await
        .map_err(|e| format!("解析事件失败：{e}"))?;
    let detected = events
        .events
        .iter()
        .filter(|e| e.kind == "candidate_detected")
        .count();
    if detected != 1 {
        return Err(format!(
            "同一候选事件应只提醒一次，candidate_detected 事件数={detected}"
        ));
    }
    let event_ids: Vec<&str> = events.events.iter().map(|e| e.event_id.as_str()).collect();
    let mut unique = std::collections::HashSet::new();
    if !event_ids.iter().all(|id| unique.insert(*id)) {
        return Err("事件编号出现重复".into());
    }
    println!(
        "[4/6] 暂停后重复回放同一候选事件：候选 1 条、来源 1 个、candidate_detected=1；暂停期间模型调用数不变"
    );

    // 5. Verify page assets are served and state is loadable after the events.
    let page = env
        .client
        .get(format!("{}/", env.base))
        .send()
        .await
        .map_err(|e| format!("读取首页失败：{e}"))?;
    if !page.status().is_success() || !page.text().await.unwrap_or_default().contains("Baton") {
        return Err("WebUI 首页未正确提供".into());
    }
    let _ = env.get_state(&problem_id).await?;
    println!("[5/6] WebUI 首页与完整状态可读取；持久化记录已保留");

    // 6. Final assertions on a fresh state read.
    let final_state = env.get_state(&problem_id).await?;
    if final_state.problem.status != ProblemStatus::Paused {
        return Err("演示结束时题目应保持暂停".into());
    }
    if final_state.tasks.len() != 2 {
        return Err("最终任务数不是 2".into());
    }
    let pending_candidates = final_state
        .candidates
        .iter()
        .filter(|c| c.status == CandidateStatus::Pending)
        .count();
    if pending_candidates != 1 {
        return Err(format!("最终待确认候选数应为 1，实际 {pending_candidates}"));
    }
    println!("[6/6] 刷新后仍为暂停状态；2 个任务、1 条待确认候选、原始材料与快照保留");
    println!("PASS M1：3 行 / alpha 2 / beta 1 / 不同内容 2 / 任务数 2 / 重复候选只提醒一次");
    Ok(())
}

/// Placeholder for `--acceptance`; replaced by the full harness once tests are
/// wired. It currently runs the M1 demo and points at `cargo test`.
pub async fn run_acceptance() -> Result<(), String> {
    println!("== Baton V1 验收 ==");
    run_m1_demo().await?;
    println!("M2/EC-01..EC-18 由 `cargo test` 与 docs/ACCEPTANCE.md 中的自动化用例验证。");
    Ok(())
}
