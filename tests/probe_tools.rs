//! Probe model + remote probe tool integration tests:
//! - ModelProbe runs through ScriptedPlanner/Executor with a mock exploration model.
//! - Probe disabled produces an explicit failure instead of a silent call.
//! - RemoteProbe performs a bounded single HTTP request, sanitizes the response,
//!   and skips model analysis when `analyze=false`.

mod common;

use baton::config::{
    AppConfig, FingerprintMode, ModelConfig, ProviderConfig, ProviderKind, RoleConfig,
};
use baton::types::*;
use common::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

const PRIVATE_MARKER: &str = "PRIVATE_MARKER_PROBE_IT";
const CANDIDATE_FLAG: &str = "flag{probe_it_candidate}";

fn install_probe_config(cfg: &mut AppConfig, base: &str) {
    cfg.workflow.mode = PlannerMode::Unconfigured;
    cfg.mock_override = false;
    cfg.providers = BTreeMap::new();
    cfg.providers.insert(
        "mock".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base.to_string(),
            api_key: Some("sk-test-probe".to_string()),
            api_key_env: None,
            timeout_secs: 5,
        },
    );
    cfg.models = BTreeMap::new();
    cfg.models.insert(
        "probe-model".to_string(),
        ModelConfig {
            provider: "mock".to_string(),
            model: "probe-model".to_string(),
            temperature: 0.1,
            max_tokens: Some(512),
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.001,
            output_cost_per_1k: 0.002,
            timeout_secs: 5,
        },
    );
    cfg.roles = RoleConfig {
        workflow_main: None,
        exploration: Some("probe-model".to_string()),
        dialogue_organizer: None,
        dialogue_reasoning: None,
        embedding: None,
    };
    cfg.probe.enabled = true;
    cfg.probe.max_input_chars = 6000;
    cfg.probe.timeout_secs = 5;
    cfg.fingerprint.mode = FingerprintMode::Local;
    cfg.fingerprint.kb_path = repo_path("data/knowledge.jsonl");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_probe_task_analyzes_material_and_records_report() {
    let answer = json!({
        "summary": "检测到疑似 RSA 题目材料",
        "observations": [
            {"text": "文件名包含 rsa", "evidence": "filename", "confidence": "high"}
        ],
        "fingerprint_text": "rsa broadcast attack coppersmith small exponent",
        "knowledge_queries": ["RSA broadcast attack"],
        "suggested_focus": ["检查公钥指数 e"]
    })
    .to_string();
    let mock = MockHttp::start(move |req: &CapturedHttp| {
        if req.method == "POST" && req.path == "/v1/chat/completions" {
            MockReply::chat_completion(&answer)
        } else {
            MockReply::json(404, "not found")
        }
    })
    .await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::ModelProbe,
        title: "模型分析材料".to_string(),
        input: json!({ "filename": "rsa_notes.txt", "focus": "检查加密参数" }),
        requirements: vec![req("rsa_notes.txt")],
    }]));
    let app = TestApp::with_scripted(planner, move |cfg| {
        install_probe_config(cfg, &base);
    })
    .await;
    let created = app
        .create(
            CreateReq::new(&format!("分析 RSA 材料 {PRIVATE_MARKER} {CANDIDATE_FLAG}"))
                .title("模型 Probe 端到端")
                .text(
                    "rsa_notes.txt",
                    &format!("{PRIVATE_MARKER}\nflag{{candidate_in_attachment}}\n"),
                )
                .markers(&[PRIVATE_MARKER]),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "模型 Probe 任务完成",
            Duration::from_secs(25),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed, "{report:?}");
    let known = report.known.join("\n");
    assert!(known.contains("模型 Probe"), "{known}");
    assert!(known.contains("检测到疑似 RSA 题目材料"), "{known}");
    assert!(
        known.contains("模型指纹候选") || known.contains("无匹配"),
        "{known}"
    );
    assert!(!known.contains(PRIVATE_MARKER), "{known}");
    assert!(!report.summary.contains(PRIVATE_MARKER));
    assert!(st.usage.external_calls >= 1);
    assert!(st.fingerprints.iter().any(|fp| fp.kind == "model"));

    let requests = mock.requests();
    // One automatic initial-fingerprint probe at creation time + one explicit
    // ModelProbe task call.
    assert_eq!(requests.len(), 2, "initial + task probe model requests");
    for request in &requests {
        let body = request.content_blob();
        assert!(!body.contains(PRIVATE_MARKER), "marker leaked: {body}");
        assert!(!body.contains(CANDIDATE_FLAG), "candidate leaked: {body}");
        assert!(body.contains("rsa_notes.txt"));
    }
    assert!(requests
        .iter()
        .any(|request| request.content_blob().contains("检查加密参数")));

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_probe_task_without_probe_enabled_fails_explicitly() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::ModelProbe,
        title: "未启用模型 Probe".to_string(),
        input: json!({}),
        requirements: Vec::new(),
    }]));
    let app = TestApp::with_scripted(planner, |_| {}).await;
    let created = app
        .create(CreateReq::new("分析材料").text("notes.txt", "alpha\n"))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "未启用模型 Probe 显式失败",
            Duration::from_secs(15),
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
    assert!(report
        .error
        .as_deref()
        .unwrap_or("")
        .contains("模型 Probe 未启用"));
    assert_eq!(st.usage.external_calls, 0);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_probe_http_single_request_and_sanitized_response() {
    let mock = MockHttp::start(move |req: &CapturedHttp| {
        if req.method == "GET" && req.path == "/status" {
            MockReply::text(
                200,
                format!("hello remote {PRIVATE_MARKER} {CANDIDATE_FLAG}"),
            )
        } else {
            MockReply::json(404, "not found")
        }
    })
    .await;
    let base = mock.base.clone();
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::RemoteProbe,
        title: "远程探测".to_string(),
        input: json!({
            "target": format!("{base}/status"),
            "method": "GET",
            "path": "/status",
            "analyze": false
        }),
        requirements: Vec::new(),
    }]));
    let app = TestApp::with_scripted(planner, |cfg| {
        cfg.probe.enabled = false;
    })
    .await;
    let created = app
        .create(CreateReq::new("探测远程靶机").markers(&[PRIVATE_MARKER]))
        .await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(
            &pid,
            "远程探测任务完成",
            Duration::from_secs(20),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed, "{report:?}");
    let known = report.known.join("\n");
    assert!(known.contains("远程探测：mode=http"), "{known}");
    assert!(known.contains("status=200"), "{known}");
    assert!(known.contains("hello remote"), "{known}");
    assert!(!known.contains(PRIVATE_MARKER), "marker leaked: {known}");
    assert!(!known.contains(CANDIDATE_FLAG), "candidate leaked: {known}");
    assert!(!report.summary.contains(PRIVATE_MARKER));
    assert_eq!(st.usage.external_calls, 1, "one HTTP probe request");

    let requests = mock.requests();
    let probes: Vec<&CapturedHttp> = requests
        .iter()
        .filter(|request| request.path == "/status")
        .collect();
    assert_eq!(probes.len(), 1, "single bounded probe request");
    assert_eq!(probes[0].method, "GET");

    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_probe_rejects_invalid_target_without_network_call() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::RemoteProbe,
        title: "非法目标".to_string(),
        input: json!({"target": "file:///etc/passwd", "mode": "http"}),
        requirements: Vec::new(),
    }]));
    let app = TestApp::with_scripted(planner, |_| {}).await;
    let created = app.create(CreateReq::new("探测远程靶机")).await;
    let pid = created.problem_id.clone();
    // The planner script bypasses validation, so the handler itself must reject it.
    let st = app
        .wait_state(
            &pid,
            "非法远程目标失败",
            Duration::from_secs(15),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Failed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    assert_eq!(st.reports[0].status, ReportStatus::Failed);
    assert!(st.reports[0]
        .error
        .as_deref()
        .unwrap_or("")
        .contains("http"));
    app.shutdown().await;
}
