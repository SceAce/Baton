//! End-to-end tests for unlimited-by-default uploads, streaming large
//! attachments, virtual-machine formats and temp-file cleanup.

mod common;

use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn assert_api_error(status: u16, body: &Value, want_status: u16, want_code: &str) {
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

async fn put_config(app: &TestApp, body: &Value) -> (u16, Value) {
    let response = app
        .client
        .put(format!("{}/api/config", app.base))
        .json(body)
        .send()
        .await
        .expect("PUT /api/config");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let value = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, value)
}

fn upload_temp_files(data_dir: &Path) -> Vec<PathBuf> {
    let root = data_dir.join("upload-tmp");
    if !root.exists() {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

fn assert_no_upload_temp_files(data_dir: &Path, context: &str) {
    let leftovers = upload_temp_files(data_dir);
    assert!(
        leftovers.is_empty(),
        "{context}: upload-tmp must not retain temporary files: {leftovers:?}"
    );
}

fn deterministic_bytes(len: usize, seed: u8) -> Vec<u8> {
    let mut out = vec![0u8; len];
    let mut x = seed as u32 + 1;
    for (idx, byte) in out.iter_mut().enumerate() {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (x >> 16) as u8 ^ (idx % 251) as u8;
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_upload_limit_is_unlimited_and_config_roundtrips_zero() {
    let app = TestApp::new().await;
    assert_eq!(app.state.config.max_upload_bytes, 0);
    assert_eq!(app.state.capabilities.max_upload_bytes, 0);

    let (status, caps) = app.get_raw("/api/capabilities").await;
    assert_eq!(status, 200);
    assert_eq!(
        caps["max_upload_bytes"], 0,
        "0 advertises unlimited: {caps}"
    );

    let (status, view) = app.get_raw("/api/config").await;
    assert_eq!(status, 200);
    let limits = if view.get("config").is_some() {
        &view["config"]["limits"]
    } else {
        &view["limits"]
    };
    assert_eq!(limits["max_upload_bytes"], 0, "default view: {view}");

    // Saving 0 explicitly persists 0 and keeps reporting unlimited.
    let (status, body) = put_config(&app, &json!({"limits": {"max_upload_bytes": 0}})).await;
    assert_eq!(status, 200, "PUT limit=0 failed: {body}");
    assert_eq!(body["config"]["limits"]["max_upload_bytes"], 0);
    let config_path = app.data_dir().join("config.toml");
    let persisted: toml::Value =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read config.toml"))
            .expect("valid TOML");
    assert_eq!(
        persisted["limits"]["max_upload_bytes"].as_integer(),
        Some(0)
    );
    let (status, got) = app.get_raw("/api/config").await;
    assert_eq!(status, 200);
    let got_limits = if got.get("config").is_some() {
        &got["config"]["limits"]
    } else {
        &got["limits"]
    };
    assert_eq!(got_limits["max_upload_bytes"], 0);

    // An explicit positive limit still persists and requires a restart.
    let (status, body) = put_config(&app, &json!({"limits": {"max_upload_bytes": 4096}})).await;
    assert_eq!(status, 200, "PUT positive limit failed: {body}");
    assert_eq!(body["config"]["limits"]["max_upload_bytes"], 4096);
    assert_eq!(body["restart_required"], true);
    let persisted: toml::Value =
        toml::from_str(&std::fs::read_to_string(&config_path).expect("read config.toml"))
            .expect("valid TOML");
    assert_eq!(
        persisted["limits"]["max_upload_bytes"].as_integer(),
        Some(4096)
    );

    // Back to 0.
    let (status, body) = put_config(&app, &json!({"limits": {"max_upload_bytes": 0}})).await;
    assert_eq!(status, 200, "PUT limit=0 again failed: {body}");
    assert_eq!(body["config"]["limits"]["max_upload_bytes"], 0);

    // Negative values are rejected by the JSON/config validation.
    let (status, body) = put_config(&app, &json!({"limits": {"max_upload_bytes": -1}})).await;
    assert_eq!(status, 400, "negative limit must fail: {body}");

    assert_no_upload_temp_files(app.data_dir(), "config-only app");
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn default_unlimited_upload_accepts_over_10mib_vm_image_end_to_end() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "校验大附件",
        "sha256sum disk.vmdk",
        vec![req("disk.vmdk")],
    )]));
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;

    // 12 MiB would be rejected under the old 10 MiB default.
    let mut bytes = deterministic_bytes(12 * 1024 * 1024, 0x42);
    bytes[0..4].copy_from_slice(b"VMDK");
    let sha = sha256_hex(&bytes);

    let created = app
        .create(
            CreateReq::new("大附件目标")
                .title("VM 大文件")
                .file("disk.vmdk", bytes.clone()),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.materials.len(), 1);
    let material = &created.state.materials[0];
    assert_eq!(material.filename, "disk.vmdk");
    assert_eq!(material.kind, MaterialKind::Other);
    assert_eq!(material.mime, "application/x-vmdk");
    assert_eq!(material.size, bytes.len() as u64);
    assert_eq!(material.sha256, sha);
    assert_eq!(material.probe.size, bytes.len() as u64);
    assert_eq!(material.probe.sha256, sha);
    assert!(material.probe.notes.iter().any(|n| n.contains("磁盘/镜像")));
    assert_no_upload_temp_files(app.data_dir(), "after successful 12 MiB create");

    // Blob content and size match.
    let blob = app.state.store.blob_path(&sha);
    assert_eq!(
        std::fs::metadata(&blob).expect("blob metadata").len(),
        bytes.len() as u64
    );
    assert_eq!(file_sha256(&blob), sha);
    assert_eq!(read_bytes(&blob), bytes);

    let st = app
        .wait_state(
            &pid,
            "大附件 shell 任务完成",
            Duration::from_secs(60),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
            },
        )
        .await;
    let task = &st.tasks[0];
    let attempt = &task.attempts[0];
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    assert!(
        report.known.iter().any(|k| k.contains(&sha)),
        "shell task must hash the copied material, report known: {:?}",
        report.known
    );

    // The workspace copy is complete and verified.
    let workspace = app.data_dir().join(&attempt.workspace_path);
    let copied = workspace.join("disk.vmdk");
    assert_eq!(
        std::fs::metadata(&copied).expect("workspace copy").len(),
        bytes.len() as u64
    );
    assert_eq!(file_sha256(&copied), sha);

    // Snapshot metadata also records the large material.
    let snapshot_id = report
        .snapshot_id
        .clone()
        .expect("12 MiB workspace still produces a snapshot");
    let detail = app.snapshot_detail(&pid, &snapshot_id).await;
    let snap_file = detail
        .files
        .iter()
        .find(|f| f.path == "disk.vmdk")
        .expect("snapshot contains disk.vmdk");
    assert_eq!(snap_file.size, bytes.len() as u64);
    assert_eq!(snap_file.sha256, sha);

    assert_no_upload_temp_files(app.data_dir(), "after task/snapshot");
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_text_uses_streaming_branch_prefix_fingerprint_and_copy() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![shell_spec_req(
        "校验大文本",
        "sha256sum huge.txt",
        vec![req("huge.txt")],
    )]));
    // Lower the in-memory probe threshold so the test exercises the streaming
    // branch with a small (~2.5 MiB) file.
    let app = TestApp::with_scripted(planner.clone(), |cfg| {
        cfg.probe_in_memory_limit_bytes = 1024 * 1024;
    })
    .await;
    assert_eq!(app.state.config.probe_in_memory_limit_bytes, 1024 * 1024);

    let line = "alpha beta gamma delta epsilon\n";
    let repeat = (2_600_000 / line.len()) + 1;
    let content = line.repeat(repeat);
    let bytes = content.into_bytes();
    assert!(bytes.len() as u64 > app.state.config.probe_in_memory_limit_bytes);
    let sha = sha256_hex(&bytes);

    let created = app
        .create(
            CreateReq::new("大文本目标")
                .title("流式大文本")
                .file("huge.txt", bytes.clone()),
        )
        .await;
    let pid = created.problem_id.clone();
    assert_eq!(created.state.materials.len(), 1);
    let material = &created.state.materials[0];
    assert_eq!(material.filename, "huge.txt");
    assert_eq!(material.kind, MaterialKind::Text);
    assert_eq!(material.mime, "text/plain");
    assert_eq!(material.size, bytes.len() as u64);
    assert_eq!(material.sha256, sha);
    assert_eq!(material.probe.size, bytes.len() as u64);
    assert_eq!(material.probe.sha256, sha);
    assert!(
        material.probe.text.is_none(),
        "streaming branch must not compute whole-file text stats"
    );
    assert!(material.probe.unknown_fields.contains(&"text".to_string()));
    assert!(material
        .probe
        .notes
        .iter()
        .any(|n| n.contains("文件较大") && n.contains("未加载全文解析")));

    // Initial fingerprinting reads a bounded prefix (kind Text) and succeeds.
    assert!(
        created
            .state
            .fingerprints
            .iter()
            .any(|f| f.material_id.as_deref() == Some(material.id.as_str())),
        "initial fingerprint should be recorded for large text: {:?}",
        created.state.fingerprints
    );

    let blob = app.state.store.blob_path(&sha);
    assert_eq!(file_sha256(&blob), sha);
    assert_eq!(read_bytes(&blob).len(), bytes.len());

    let st = app
        .wait_state(
            &pid,
            "大文本 shell 任务完成",
            Duration::from_secs(60),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
            },
        )
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    assert!(
        report.known.iter().any(|k| k.contains(&sha)),
        "shell task must hash the workspace copy: {:?}",
        report.known
    );
    let attempt = &st.tasks[0].attempts[0];
    let copied = app
        .data_dir()
        .join(&attempt.workspace_path)
        .join("huge.txt");
    assert_eq!(
        std::fs::metadata(&copied).expect("workspace copy").len(),
        bytes.len() as u64
    );
    assert_eq!(file_sha256(&copied), sha);

    assert_no_upload_temp_files(app.data_dir(), "after large streaming text upload");
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_uploads_clean_up_temporary_files() {
    const LIMIT: usize = 1024;
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |cfg| {
        cfg.max_upload_bytes = LIMIT;
    })
    .await;
    assert_eq!(app.state.config.max_upload_bytes, LIMIT);

    // Over-limit single file.
    let (status, body) = app
        .create_raw(
            CreateReq::new("超限单文件")
                .title("超限")
                .file("big.txt", "a".repeat(LIMIT + 1)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains(&(LIMIT + 1).to_string())
            && err_message(&body).contains(&LIMIT.to_string()),
        "message should include actual and limit: {body}"
    );
    assert_no_upload_temp_files(app.data_dir(), "after over-limit single upload");

    // Over-limit total across two files.
    let (status, body) = app
        .create_raw(
            CreateReq::new("超限总量")
                .title("超限总量")
                .file("a.txt", "a".repeat(600))
                .file("b.txt", "b".repeat(600)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert!(
        err_message(&body).contains("1200") && err_message(&body).contains(&LIMIT.to_string()),
        "message should include total and limit: {body}"
    );
    assert_no_upload_temp_files(app.data_dir(), "after over-limit total upload");

    // Unknown format.
    let (status, body) = app
        .create_raw(
            CreateReq::new("未知格式")
                .title("未知格式")
                .file("mystery.dat", vec![0x01u8, 0x02, 0x03, 0x04, 0x05]),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert_no_upload_temp_files(app.data_dir(), "after unknown format upload");

    // Duplicate filename.
    let (status, body) = app
        .create_raw(
            CreateReq::new("重复文件名")
                .title("重复文件名")
                .file("dup.txt", b"one".to_vec())
                .file("dup.txt", b"two".to_vec()),
        )
        .await;
    assert_api_error(status, &body, 400, "duplicate_filename");
    assert_no_upload_temp_files(app.data_dir(), "after duplicate filename upload");

    // Upload path failures on an existing problem clean up as well.
    let created = app
        .create(
            CreateReq::new("材料上传目标")
                .title("材料上传")
                .text("sample.txt", "small text\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "初始收敛", Duration::from_secs(20), |st| {
        st.problem.status == ProblemStatus::WaitingUser && st.runs.len() == 1
    })
    .await;

    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new().file("big.txt", "a".repeat(LIMIT + 1)),
        )
        .await;
    assert_api_error(status, &body, 413, "payload_too_large");
    assert_no_upload_temp_files(app.data_dir(), "after over-limit material upload");

    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new().file("mystery.dat", vec![0x01u8, 0x02, 0x03]),
        )
        .await;
    assert_api_error(status, &body, 415, "unknown_format");
    assert_no_upload_temp_files(app.data_dir(), "after unknown format material upload");

    let (status, body) = app
        .upload_raw(
            &pid,
            UploadReq::new()
                .file("dup.txt", b"one".to_vec())
                .file("dup.txt", b"two".to_vec()),
        )
        .await;
    assert_api_error(status, &body, 400, "duplicate_filename");
    assert_no_upload_temp_files(app.data_dir(), "after duplicate material upload");

    assert!(app.list_problems().await.problems.len() == 1);
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_materials_accepts_over_10mib_attachment_and_cleans_temp() {
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let created = app
        .create(
            CreateReq::new("追加大附件")
                .title("追加大附件")
                .text("sample.txt", "small text\n"),
        )
        .await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "初始收敛", Duration::from_secs(20), |st| {
        st.problem.status == ProblemStatus::WaitingUser && st.runs.len() == 1
    })
    .await;

    let bytes = deterministic_bytes(11 * 1024 * 1024, 0x7a);
    let sha = sha256_hex(&bytes);
    let state = app
        .upload(
            &pid,
            UploadReq::new()
                .file("extra.img", bytes.clone())
                .allow_external(false),
        )
        .await;
    assert_eq!(state.materials.len(), 2);
    let material = state
        .materials
        .iter()
        .find(|m| m.filename == "extra.img")
        .expect("uploaded material");
    assert_eq!(material.kind, MaterialKind::Other);
    assert_eq!(material.mime, "application/octet-stream");
    assert_eq!(material.size, bytes.len() as u64);
    assert_eq!(material.sha256, sha);
    assert_eq!(material.probe.size, bytes.len() as u64);
    assert!(material.probe.notes.iter().any(|n| n.contains("磁盘/镜像")));
    let blob = app.state.store.blob_path(&sha);
    assert_eq!(
        std::fs::metadata(&blob).expect("blob metadata").len(),
        bytes.len() as u64
    );
    assert_eq!(file_sha256(&blob), sha);
    assert_no_upload_temp_files(app.data_dir(), "after successful 11 MiB material append");

    let st = app
        .wait_state(
            &pid,
            "追加材料后收敛",
            Duration::from_secs(20),
            |st| {
                st.problem.status == ProblemStatus::WaitingUser
                    && st.materials.len() == 2
                    && st.runs.len() >= 2
            },
        )
        .await;
    assert_eq!(st.materials.len(), 2);
    assert_eq!(
        planner.calls(),
        2,
        "one initial round + one upload-driven round"
    );
    app.shutdown().await;
}
