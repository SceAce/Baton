//! Tools layer HTTP CRUD + hot reload + CLI tool execution integration tests.

mod common;

use baton::config::{ProviderConfig, ProviderKind};
use baton::tools::store::{ssh_hosts_config_path, tools_config_path};
use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::time::Duration;

async fn put_json(app: &TestApp, path: &str, body: &Value) -> (u16, Value) {
    let resp = app
        .client
        .put(format!("{}{}", app.base, path))
        .json(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("PUT {path} failed: {e}"));
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn delete_json(app: &TestApp, path: &str) -> (u16, Value) {
    let resp = app
        .client
        .delete(format!("{}{}", app.base, path))
        .send()
        .await
        .unwrap_or_else(|e| panic!("DELETE {path} failed: {e}"));
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn error_code(body: &Value) -> &str {
    body.get("error")
        .and_then(|err| err.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn error_message(body: &Value) -> &str {
    body.get("error")
        .and_then(|err| err.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn tool_by_name<'a>(body: &'a Value, name: &str) -> &'a Value {
    body.get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == name))
        .unwrap_or_else(|| panic!("tool {name} not found in {body}"))
}

#[cfg(unix)]
fn assert_mode_600(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "{} must be 0600", path.display());
}

const SECRET: &str = "sk-tools-secret-should-not-leak";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tools_crud_api_lifecycle_persistence_and_hot_reload() {
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |cfg| {
        cfg.providers.insert(
            "secret-provider".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: "http://127.0.0.1:9/v1".to_string(),
                api_key: Some(SECRET.to_string()),
                api_key_env: None,
                timeout_secs: 30,
            },
        );
    })
    .await;
    let config_path = app.state.config.config_file_path();
    let tools_path = tools_config_path(&app.state.config);
    let _ssh_path = ssh_hosts_config_path(&app.state.config);

    // ---- initial built-in catalog ----
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200, "GET /api/tools failed: {body}");
    assert_eq!(body["count"], 9);
    assert_eq!(body["settings"]["disabled_builtins"], json!([]));
    assert_eq!(body["settings"]["disabled_mcp_tools"], json!([]));
    assert_eq!(body["settings"]["local_sudo_password_configured"], false);
    assert!(!body.to_string().contains(SECRET));
    let shell = tool_by_name(&body, "shell");
    assert_eq!(shell["enabled"], true);
    assert_eq!(shell["source"], "builtin");
    assert_eq!(shell["scope"], "local");
    assert_eq!(shell["can_edit"], false);
    assert_eq!(shell["can_delete"], false);
    assert_eq!(shell["available"], true);
    assert_eq!(shell["network"], "local");
    assert_eq!(shell["tool_network"], "local");
    assert!(shell["path"].is_null());
    assert!(shell["args_template"].is_null());
    assert!(shell["ssh_host"].is_null());
    assert_eq!(shell["use_sudo"], false);
    assert!(shell["mcp_server"].is_null());
    assert_eq!(shell["tags"], json!([]));
    assert!(shell["command_template"].is_null());
    assert_eq!(shell["timeout_secs"], 600);
    let dialogue = tool_by_name(&body, "dialogue");
    assert_eq!(dialogue["enabled"], true);
    assert_eq!(dialogue["source"], "builtin");
    assert_eq!(dialogue["available"], false);
    assert!(dialogue["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("对话服务未配置"));

    // ---- POST create CLI tool ----
    let create_body = json!({
        "name": "checksec",
        "title": "Checksec 检查",
        "description": "检查 ELF 二进制保护机制",
        "scope": "local",
        "path": "/usr/bin/checksec",
        "args_template": "--file={filename} --output={format}",
        "prompt_usage": "显式用法：{\"filename\":\"ELF\"}",
        "timeout_secs": 30,
        "requires_materials": true,
        "use_sudo": false,
        "enabled": true,
        "tags": ["binary", "pwn"]
    });
    let (status, body) = app.post_json_raw("/api/tools", &create_body).await;
    assert_eq!(status, 201, "POST create failed: {body}");
    assert_eq!(body["ok"], true);
    assert!(!body.to_string().contains(SECRET));
    let created = &body["tool"];
    assert_eq!(created["name"], "checksec");
    assert_eq!(created["source"], "cli");
    assert_eq!(created["scope"], "local");
    assert_eq!(created["can_edit"], true);
    assert_eq!(created["can_delete"], true);
    assert_eq!(created["enabled"], true);
    assert_eq!(created["available"], true);
    assert_eq!(created["network"], "local");
    assert_eq!(created["tool_network"], "local");
    assert_eq!(created["timeout_secs"], 30);
    assert_eq!(created["requires_materials"], true);
    assert_eq!(created["path"], "/usr/bin/checksec");
    assert_eq!(
        created["args_template"],
        "--file={filename} --output={format}"
    );
    assert_eq!(created["tags"], json!(["binary", "pwn"]));
    assert_eq!(created["use_sudo"], false);
    assert!(created["ssh_host"].is_null());
    assert_eq!(
        created["command_template"],
        "/usr/bin/checksec --file={filename} --output={format}"
    );
    assert_eq!(created["prompt_usage"], "显式用法：{\"filename\":\"ELF\"}");
    assert_eq!(
        created["input_schema"]["required"],
        json!(["filename", "format"])
    );
    assert_eq!(
        created["input_schema"]["properties"]["filename"]["type"],
        "string"
    );
    assert_eq!(
        created["input_schema"]["properties"]["format"]["type"],
        "string"
    );

    // GET reflects the new tool and state.tools hot update.
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 10);
    let checksec = tool_by_name(&body, "checksec");
    assert_eq!(checksec["source"], "cli");
    assert!(app.state.tools.find_by_name("checksec").is_some());

    // Tools persisted separately from config.toml with 0600 permissions.
    let tools_text = std::fs::read_to_string(&tools_path).expect("tools.toml written");
    assert!(tools_text.contains("[cli_tools.checksec]"), "{tools_text}");
    assert!(tools_text.contains("scope = \"local\""), "{tools_text}");
    assert!(
        tools_text.contains("path = \"/usr/bin/checksec\""),
        "{tools_text}"
    );
    assert!(
        tools_text.contains("args_template = \"--file={filename} --output={format}\""),
        "{tools_text}"
    );
    assert!(tools_text.contains("timeout_secs = 30"), "{tools_text}");
    assert!(
        tools_text.contains("requires_materials = true"),
        "{tools_text}"
    );
    assert!(tools_text.contains("enabled = true"), "{tools_text}");
    assert!(!tools_text.contains(SECRET));
    #[cfg(unix)]
    assert_mode_600(&tools_path);

    // ---- invalid creations ----
    let (status, body) = app.post_json_raw("/api/tools", &create_body).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "tool_exists");

    let mut bad_name = create_body.clone();
    bad_name["name"] = json!("BadName");
    let (status, body) = app.post_json_raw("/api/tools", &bad_name).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");
    assert!(!error_message(&body).is_empty());

    let mut bad_template = create_body.clone();
    bad_template["name"] = json!("bad_template");
    bad_template["args_template"] = json!("echo {");
    let (status, body) = app.post_json_raw("/api/tools", &bad_template).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");

    let mut empty_placeholder = create_body.clone();
    empty_placeholder["name"] = json!("empty_placeholder");
    empty_placeholder["args_template"] = json!("echo {}");
    let (status, body) = app.post_json_raw("/api/tools", &empty_placeholder).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");

    let mut builtin_name = create_body.clone();
    builtin_name["name"] = json!("shell");
    let (status, body) = app.post_json_raw("/api/tools", &builtin_name).await;
    assert_eq!(status, 400);
    assert!(matches!(error_code(&body), "tool_exists" | "invalid_tool"));

    let mut reserved_prefix = create_body.clone();
    reserved_prefix["name"] = json!("mcp__evil");
    let (status, body) = app.post_json_raw("/api/tools", &reserved_prefix).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");

    let mut missing_title = create_body.clone();
    missing_title["name"] = json!("no_title");
    missing_title.as_object_mut().unwrap().remove("title");
    let (status, body) = app.post_json_raw("/api/tools", &missing_title).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");

    let mut remote_without_host = create_body.clone();
    remote_without_host["name"] = json!("remote_bad");
    remote_without_host["scope"] = json!("remote");
    let (status, body) = app.post_json_raw("/api/tools", &remote_without_host).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");
    assert!(error_message(&body).contains("ssh_host"));

    // ---- PUT update CLI tool ----
    let (status, body) = put_json(
        &app,
        "/api/tools/checksec",
        &json!({"title": "Checksec v2", "timeout_secs": 45, "enabled": false}),
    )
    .await;
    assert_eq!(status, 200, "PUT CLI failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["tool"]["title"], "Checksec v2");
    assert_eq!(body["tool"]["timeout_secs"], 45);
    assert_eq!(body["tool"]["enabled"], false);
    assert_eq!(body["tool"]["available"], false);
    assert_eq!(body["tool"]["reason"], "工具已禁用");
    assert_eq!(
        body["tool"]["command_template"],
        "/usr/bin/checksec --file={filename} --output={format}"
    );
    assert_eq!(
        body["tool"]["prompt_usage"],
        "显式用法：{\"filename\":\"ELF\"}"
    );

    // Clear prompt_usage (null -> auto-generated) and re-enable.
    let (status, body) = put_json(
        &app,
        "/api/tools/checksec",
        &json!({"prompt_usage": null, "enabled": true}),
    )
    .await;
    assert_eq!(status, 200, "PUT CLI clear prompt failed: {body}");
    assert_eq!(body["tool"]["enabled"], true);
    assert_eq!(body["tool"]["available"], true);
    assert_eq!(
        body["tool"]["prompt_usage"],
        "{\"filename\":\"...\",\"format\":\"...\"}；检查 ELF 二进制保护机制"
    );
    let tools_text = std::fs::read_to_string(&tools_path).expect("tools.toml");
    assert!(
        tools_text.contains("title = \"Checksec v2\""),
        "{tools_text}"
    );
    assert!(tools_text.contains("timeout_secs = 45"), "{tools_text}");
    assert!(!tools_text.contains("显式用法"), "{tools_text}");

    // Renaming a CLI tool is rejected; unknown tool is 404.
    let (status, body) = put_json(&app, "/api/tools/checksec", &json!({"name": "renamed"})).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "invalid_tool");
    let (status, body) = put_json(&app, "/api/tools/ghost", &json!({"enabled": false})).await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "tool_not_found");

    // ---- PUT toggle builtin enabled ----
    let (status, body) = put_json(&app, "/api/tools/dialogue", &json!({"enabled": false})).await;
    assert_eq!(status, 200, "disable builtin failed: {body}");
    assert_eq!(body["tool"]["enabled"], false);
    assert_eq!(body["tool"]["available"], false);
    assert_eq!(body["tool"]["reason"], "工具已禁用");
    assert_eq!(body["tool"]["source"], "builtin");
    assert_eq!(body["tool"]["can_edit"], false);
    assert_eq!(body["tool"]["can_delete"], false);
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(tool_by_name(&body, "dialogue")["enabled"], false);
    assert_eq!(body["settings"]["disabled_builtins"], json!(["dialogue"]));
    let tools_text = std::fs::read_to_string(&tools_path).expect("tools.toml");
    assert!(
        tools_text.contains("disabled_builtins = [\"dialogue\"]"),
        "disabled list persisted: {tools_text}"
    );
    #[cfg(unix)]
    assert_mode_600(&tools_path);

    let (status, body) = put_json(&app, "/api/tools/dialogue", &json!({"enabled": true})).await;
    assert_eq!(status, 200, "enable builtin failed: {body}");
    assert_eq!(body["tool"]["enabled"], true);
    assert_ne!(body["tool"]["reason"], "工具已禁用");

    // Built-in tools only accept enabled; other fields are rejected.
    let (status, body) = put_json(&app, "/api/tools/shell", &json!({"title": "改名"})).await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "tool_readonly");
    assert!(error_message(&body).contains("内置工具只能启用或禁用"));
    let (status, body) = put_json(
        &app,
        "/api/tools/shell",
        &json!({"enabled": false, "title": "改名"}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "tool_readonly");

    // ---- unrelated config save preserves tools and keeps config.toml clean ----
    let (status, _body) = put_json(&app, "/api/tools/dialogue", &json!({"enabled": false})).await;
    assert_eq!(status, 200);
    let (status, body) = put_json(&app, "/api/config", &json!({})).await;
    assert_eq!(status, 200, "PUT /api/config failed: {body}");
    assert_eq!(body["ok"], true);
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 10);
    assert_eq!(tool_by_name(&body, "checksec")["title"], "Checksec v2");
    assert_eq!(tool_by_name(&body, "dialogue")["enabled"], false);
    let config_text = std::fs::read_to_string(&config_path).expect("config file written");
    assert!(config_text.contains(SECRET));
    assert!(!config_text.contains("[tool_settings]"), "{config_text}");
    assert!(!config_text.contains("[custom_tools"), "{config_text}");
    let tools_text = std::fs::read_to_string(&tools_path).expect("tools.toml");
    assert!(tools_text.contains("[cli_tools.checksec]"), "{tools_text}");
    assert!(
        tools_text.contains("disabled_builtins = [\"dialogue\"]"),
        "{tools_text}"
    );
    #[cfg(unix)]
    assert_mode_600(&config_path);

    // ---- DELETE ----
    let (status, body) = delete_json(&app, "/api/tools/shell").await;
    assert_eq!(status, 400);
    assert_eq!(error_code(&body), "builtin_tool");
    assert!(error_message(&body).contains("内置工具不能删除，只能禁用"));

    let (status, body) = delete_json(&app, "/api/tools/ghost").await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "tool_not_found");

    let (status, body) = delete_json(&app, "/api/tools/checksec").await;
    assert_eq!(status, 200, "DELETE CLI failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["deleted"], "checksec");
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 9);
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["name"] != "checksec"));
    assert!(app.state.tools.find_by_name("checksec").is_none());
    let tools_text = std::fs::read_to_string(&tools_path).expect("tools.toml");
    assert!(!tools_text.contains("checksec"), "{tools_text}");
    assert!(
        tools_text.contains("disabled_builtins = [\"dialogue\"]"),
        "{tools_text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_tool_created_via_api_executes_through_workflow_and_executor() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "用自定义工具查看文件".to_string(),
        input: json!({"_tool": "show_file", "label": "hello world", "filename": "notes.txt"}),
        requirements: vec![req("notes.txt")],
    }]));

    let app = TestApp::with_scripted(planner, |_| {}).await;
    let (status, body) = app
        .post_json_raw(
            "/api/tools",
            &json!({
                "name": "show_file",
                "title": "显示文件",
                "description": "打印标签并输出文件内容",
                "scope": "local",
                "path": "/bin/sh",
                "args_template": "-c 'printf \"tool-output:%s\\n\" \"$1\"; cat \"$2\"' _ {label} {filename}",
                "timeout_secs": 20
            }),
        )
        .await;
    assert_eq!(status, 201, "create tool failed: {body}");

    let created = app
        .create(
            CreateReq::new("运行自定义工具")
                .title("自定义工具端到端")
                .text("notes.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "自定义工具任务完成",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    assert_eq!(st.tasks[0].kind, TaskKind::Custom);
    assert_eq!(st.tasks[0].input["_tool"], "show_file");
    let report = &st.tasks[0]
        .latest_report
        .clone()
        .unwrap_or_else(|| st.reports[0].clone());
    assert_eq!(report.status, ReportStatus::Completed);
    let stdout_entry = report
        .known
        .iter()
        .find(|entry| entry.starts_with("stdout: "))
        .expect("stdout summary");
    assert!(
        stdout_entry.contains("tool-output:hello world"),
        "{stdout_entry}"
    );
    assert!(stdout_entry.contains("alpha"), "{stdout_entry}");
    assert!(report.snapshot_id.is_some());

    // Task kind persisted as "custom" in SQLite and reloaded correctly.
    let task = &st.tasks[0];
    assert_eq!(task.kind.as_str(), "custom");
    assert!(app
        .data_dir()
        .join("problems")
        .join(&pid)
        .join("attempts")
        .join(task.current_attempt_id.clone().expect("attempt id"))
        .join("workspace")
        .join("notes.txt")
        .exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_tool_without_materials_skips_workspace_copy() {
    let planner = ScriptedPlanner::new();
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "列出工作区".to_string(),
        input: json!({"_tool": "list_ws"}),
        requirements: Vec::new(),
    }]));

    let app = TestApp::with_scripted(planner, |_| {}).await;
    let (status, body) = app
        .post_json_raw(
            "/api/tools",
            &json!({
                "name": "list_ws",
                "title": "列出工作区",
                "description": "列出工作区文件，不读取题目材料",
                "scope": "local",
                "path": "/bin/sh",
                "args_template": "-c 'ls -A'",
                "timeout_secs": 20,
                "requires_materials": false
            }),
        )
        .await;
    assert_eq!(status, 201, "create tool failed: {body}");
    assert_eq!(body["tool"]["requires_materials"], false);

    let created = app
        .create(
            CreateReq::new("运行无材料工具")
                .title("无材料工具不复制附件")
                .text("notes.txt", "alpha\nbeta\n"),
        )
        .await;
    let pid = created.problem_id.clone();

    let st = app
        .wait_state(
            &pid,
            "无材料自定义工具完成",
            Duration::from_secs(30),
            |st| {
                st.tasks.len() == 1
                    && st.tasks[0].status == TaskStatus::Completed
                    && st.reports.len() == 1
                    && st.reports[0].processed_round.is_some()
            },
        )
        .await;
    let task = &st.tasks[0];
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    let known_text = report.known.join("\n");
    assert!(
        !known_text.contains("notes.txt"),
        "material must not be copied: {known_text}"
    );
    let workspace = app
        .data_dir()
        .join("problems")
        .join(&pid)
        .join("attempts")
        .join(task.current_attempt_id.clone().expect("attempt id"))
        .join("workspace");
    assert!(
        !workspace.join("notes.txt").exists(),
        "workspace should not contain material copy: {}",
        workspace.display()
    );
}
