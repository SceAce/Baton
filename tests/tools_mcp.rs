//! MCP client/API integration tests using a local Python stdlib fake server
//! and an HTTP mock server.

mod common;

use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const MCP_SCRIPT: &str = r#"
import sys, json, os, time

framed = "--framed" in sys.argv

tools = [
    {"name": "echo", "description": "echo text",
     "inputSchema": {"type": "object", "required": ["text"],
                     "properties": {"text": {"type": "string", "minLength": 1}}}},
    {"name": "fail_tool", "description": "returns isError",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "bad_tool", "description": "jsonrpc error",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "slow_tool", "description": "sleeps",
     "inputSchema": {"type": "object", "properties": {}}},
    {"name": "bad name!", "description": "invalid name",
     "inputSchema": {"type": "object"}},
]

def send(obj):
    data = json.dumps(obj)
    if framed:
        body = data.encode("utf-8")
        sys.stdout.buffer.write(("Content-Length: %d\r\n\r\n" % len(body)).encode("ascii"))
        sys.stdout.buffer.write(body)
        sys.stdout.buffer.flush()
    else:
        sys.stdout.write(data + "\n")
        sys.stdout.flush()

sys.stderr.write("fake-mcp-started\n")
sys.stderr.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    try:
        msg = json.loads(raw)
    except Exception:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "1.0"}}})
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        cursor = params.get("cursor")
        if cursor is None:
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "tools": tools[:2], "nextCursor": "p2"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {"tools": tools[2:]}})
    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments") or {}
        if name == "echo":
            text = str(args.get("text", ""))
            if text == "leak":
                text = "token=" + os.environ.get("TEST_TOKEN", "")
            else:
                text = "echo:" + text
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": text}], "isError": False}})
        elif name == "fail_tool":
            send({"jsonrpc": "2.0", "id": mid, "result": {
                "content": [{"type": "text", "text": "tool failed badly"}], "isError": True}})
        elif name == "bad_tool":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32000, "message": "boom"}})
        elif name == "slow_tool":
            time.sleep(30)
            send({"jsonrpc": "2.0", "id": mid, "result": {"content": []}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unknown tool"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})
"#;

fn write_mcp_script() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("mcp script tempdir");
    let path = dir.path().join("fake_mcp.py");
    std::fs::write(&path, MCP_SCRIPT).expect("write fake mcp script");
    (dir, path)
}

fn tool_by_name<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == name))
        .unwrap_or_else(|| panic!("tool {name} not found in {body}"))
}

fn mcp_server_by_id<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["servers"]
        .as_array()
        .and_then(|servers| servers.iter().find(|server| server["id"] == id))
        .unwrap_or_else(|| panic!("server {id} not found in {body}"))
}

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

const ENV_SECRET: &str = "mcp-env-secret-should-not-leak";
const HEADER_SECRET: &str = "Bearer mcp-header-secret-should-not-leak";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_stdio_discovery_crud_visibility_and_redaction() {
    let (_script_dir, script) = write_mcp_script();
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |_| {}).await;

    let (status, body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 0);

    // Invalid creation.
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({"id": "bad", "transport": "stdio"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_mcp_server");

    // Create a stdio MCP server with a write-only env secret.
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "mcpfake",
                "title": "Fake MCP",
                "description": "test server",
                "transport": "stdio",
                "path": "/usr/bin/python3",
                "args": [script.to_string_lossy(), "--mode", "normal"],
                "env": {"TEST_TOKEN": ENV_SECRET},
                "timeout_secs": 2
            }),
        )
        .await;
    assert_eq!(status, 201, "create mcp failed: {body}");
    assert_eq!(body["ok"], true);
    assert!(!body.to_string().contains(ENV_SECRET));
    assert_eq!(body["discovery_error"], Value::Null);
    assert_eq!(body["discovered"]["count"], 4);
    let discovered_names: Vec<&str> = body["discovered"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(discovered_names.contains(&"echo"), "{discovered_names:?}");
    assert!(discovered_names.contains(&"fail_tool"));
    assert!(!discovered_names.contains(&"bad name!"));
    let server = &body["server"];
    assert_eq!(server["id"], "mcpfake");
    assert_eq!(server["transport"], "stdio");
    assert_eq!(server["status"], "ok");
    assert_eq!(server["env_keys"], json!(["TEST_TOKEN"]));
    assert_eq!(server["env_configured"], true);
    assert_eq!(server["header_keys"], json!([]));
    assert_eq!(server["headers_configured"], false);
    assert_eq!(server["tools"].as_array().unwrap().len(), 4);
    assert!(!body.to_string().contains("TEST_TOKEN\":\""));

    // Duplicate create is rejected.
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({"id": "mcpfake", "transport": "stdio", "path": "/usr/bin/python3"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "mcp_server_exists");

    // GET servers hides secrets and reports discovery status.
    let (status, body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 1);
    let listed = mcp_server_by_id(&body, "mcpfake");
    assert_eq!(listed["status"], "ok");
    assert_eq!(listed["env_keys"], json!(["TEST_TOKEN"]));
    assert!(!body.to_string().contains(ENV_SECRET));

    // GET /api/tools exposes MCP tools with composite ids.
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    let echo = tool_by_name(&body, "mcp__mcpfake__echo");
    assert_eq!(echo["source"], "mcp");
    assert_eq!(echo["scope"], "local");
    assert_eq!(echo["mcp_server"], "mcpfake");
    assert_eq!(echo["mcp_tool_name"], "echo");
    assert_eq!(echo["title"], "Fake MCP / echo");
    assert_eq!(echo["can_edit"], false);
    assert_eq!(echo["can_delete"], false);
    assert_eq!(echo["enabled"], true);
    assert_eq!(echo["available"], true);
    assert_eq!(echo["input_schema"]["required"], json!(["text"]));
    assert!(echo["prompt_usage"]
        .as_str()
        .unwrap_or_default()
        .contains("\"text\":\"...\""));
    assert!(!body.to_string().contains(ENV_SECRET));

    // Disable one MCP tool, then re-enable it.
    let (status, body) = put_json(
        &app,
        "/api/tools/mcp__mcpfake__echo",
        &json!({"enabled": false}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["tool"]["enabled"], false);
    assert_eq!(body["tool"]["available"], false);
    assert_eq!(body["tool"]["reason"], "工具已禁用");
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(
        body["settings"]["disabled_mcp_tools"],
        json!(["mcp__mcpfake__echo"])
    );
    assert!(app
        .state
        .tools
        .resolve_tool("mcp__mcpfake__echo")
        .unwrap_err()
        .contains("工具已禁用"));

    let (status, body) = put_json(
        &app,
        "/api/tools/mcp__mcpfake__echo",
        &json!({"enabled": true}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["tool"]["enabled"], true);

    // MCP tool rejects other fields on PUT.
    let (status, body) = put_json(
        &app,
        "/api/tools/mcp__mcpfake__echo",
        &json!({"enabled": true, "title": "rename"}),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "tool_readonly");

    // MCP tool cannot be deleted standalone.
    let (status, body) = delete_json(&app, "/api/tools/mcp__mcpfake__echo").await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "tool_readonly");

    // PUT server: env/headers replace as a whole, secrets write-only.
    let (status, body) = put_json(
        &app,
        "/api/mcp-servers/mcpfake",
        &json!({
            "env": {"NEW_TOKEN": ENV_SECRET},
            "headers": {"Authorization": HEADER_SECRET}
        }),
    )
    .await;
    assert_eq!(status, 200, "update mcp failed: {body}");
    assert_eq!(body["server"]["env_keys"], json!(["NEW_TOKEN"]));
    assert_eq!(body["server"]["header_keys"], json!(["Authorization"]));
    assert_eq!(body["server"]["env_configured"], true);
    assert_eq!(body["server"]["headers_configured"], true);
    assert!(!body.to_string().contains(ENV_SECRET));
    assert!(!body.to_string().contains(HEADER_SECRET));

    // Clear env/headers.
    let (status, body) = put_json(
        &app,
        "/api/mcp-servers/mcpfake",
        &json!({"clear_env": true, "clear_headers": true}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["server"]["env_keys"], json!([]));
    assert_eq!(body["server"]["header_keys"], json!([]));
    assert_eq!(body["server"]["env_configured"], false);

    // Refresh + test endpoints.
    let (status, body) = app.post_json_raw("/api/tools/refresh", &json!({})).await;
    assert_eq!(status, 200);
    let entry = &body["mcp_servers"][0];
    assert_eq!(entry["id"], "mcpfake");
    assert_eq!(entry["status"], "ok");
    assert_eq!(entry["tool_count"], 4);
    assert_eq!(entry["error"], Value::Null);

    let (status, body) = app
        .post_json_raw("/api/mcp-servers/mcpfake/test", &json!({}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["tools"].as_array().unwrap().len(), 4);
    assert!(body["latency_ms"].is_number());

    // Deleting the server removes its MCP tools.
    let (status, body) = delete_json(&app, "/api/mcp-servers/mcpfake").await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["deleted"], "mcpfake");
    let (status, body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 0);
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert!(body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| !tool["name"]
            .as_str()
            .unwrap_or("")
            .starts_with("mcp__mcpfake__")));
    // Failed discovery: server still created, status error, test reports failure.
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "broken",
                "transport": "stdio",
                "path": "/nonexistent/baton-mcp-binary",
                "timeout_secs": 1
            }),
        )
        .await;
    assert_eq!(status, 201, "broken create failed: {body}");
    assert!(body["discovery_error"].is_string());
    assert_eq!(body["server"]["status"], "error");
    assert_eq!(body["server"]["tools"], json!([]));
    let (status, body) = app
        .post_json_raw("/api/mcp-servers/broken/test", &json!({}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], false);
    assert!(body["error"].is_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_framed_stdio_discovery_and_tool_execution_outcomes() {
    let (_script_dir, script) = write_mcp_script();
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;

    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "framed",
                "title": "Framed MCP",
                "transport": "stdio",
                "path": "/usr/bin/python3",
                "args": [script.to_string_lossy(), "--framed"],
                "env": {"TEST_TOKEN": ENV_SECRET},
                "timeout_secs": 2
            }),
        )
        .await;
    assert_eq!(status, 201, "create framed mcp failed: {body}");
    assert_eq!(body["discovered"]["count"], 4);

    // ---- successful MCP task execution ----
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "调用 MCP echo".to_string(),
        input: json!({"_tool": "mcp__framed__echo", "text": "hello mcp"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("MCP echo")).await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "MCP echo 完成", Duration::from_secs(30), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
                && st.reports[0].processed_round.is_some()
        })
        .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Completed);
    assert!(
        report
            .known
            .iter()
            .any(|entry| entry.contains("echo:hello mcp")),
        "known={:?}",
        report.known
    );
    assert!(
        report.summary.contains("echo:hello mcp"),
        "{}",
        report.summary
    );
    assert!(report.snapshot_id.is_some());

    // local stdio does not count as an external call
    assert_eq!(st.usage.external_calls, 0);

    // ---- secret from env echoed by tool is redacted ----
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "MCP 泄密测试".to_string(),
        input: json!({"_tool": "mcp__framed__echo", "text": "leak"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("MCP leak")).await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "MCP leak 完成", Duration::from_secs(30), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
        })
        .await;
    let report_text = serde_json::to_string(&st.reports[0]).unwrap();
    assert!(!report_text.contains(ENV_SECRET), "{report_text}");
    assert!(report_text.contains("[REDACTED]"), "{report_text}");

    // ---- isError=true maps to Failed ----
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "MCP fail_tool".to_string(),
        input: json!({"_tool": "mcp__framed__fail_tool"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("MCP fail")).await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "MCP fail 完成", Duration::from_secs(30), |st| {
            st.tasks.len() == 1 && st.tasks[0].status == TaskStatus::Failed && st.reports.len() == 1
        })
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Failed);
    let error = report.error.as_deref().unwrap_or("");
    assert!(error.contains("tool failed badly"), "{error}");
    assert!(report.snapshot_id.is_some());

    // ---- JSON-RPC error maps to Failed ----
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "MCP bad_tool".to_string(),
        input: json!({"_tool": "mcp__framed__bad_tool"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("MCP bad")).await;
    let pid = created.problem_id.clone();
    let st = app
        .wait_state(&pid, "MCP bad 完成", Duration::from_secs(30), |st| {
            st.tasks.len() == 1 && st.tasks[0].status == TaskStatus::Failed && st.reports.len() == 1
        })
        .await;
    let error = st.reports[0].error.clone().unwrap_or_default();
    assert!(error.contains("boom"), "{error}");

    // ---- timeout maps to Failed and kills the server process ----
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "MCP slow_tool".to_string(),
        input: json!({"_tool": "mcp__framed__slow_tool"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("MCP slow")).await;
    let pid = created.problem_id.clone();
    let started = Instant::now();
    let st = app
        .wait_state(&pid, "MCP slow 超时", Duration::from_secs(20), |st| {
            st.tasks.len() == 1 && st.tasks[0].status == TaskStatus::Failed && st.reports.len() == 1
        })
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "MCP timeout should abort promptly: {:?}",
        started.elapsed()
    );
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Failed);
    let error = report.error.clone().unwrap_or_default();
    assert!(error.contains("超时"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_http_server_discovery_and_call() {
    let mock = MockHttp::start(|req| {
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let method = body["method"].as_str().unwrap_or("");
        let id = body.get("id").cloned().unwrap_or(Value::Null);
        let reply = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "http-fake", "version": "1"}
                }
            }),
            "notifications/initialized" => json!({}),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [{
                        "name": "http_echo",
                        "description": "HTTP echo",
                        "inputSchema": {
                            "type": "object",
                            "required": ["text"],
                            "properties": {"text": {"type": "string"}}
                        }
                    }]
                }
            }),
            "tools/call" => {
                let text = body["params"]["arguments"]["text"].as_str().unwrap_or("");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{"type": "text", "text": format!("http:{text}")}],
                        "isError": false
                    }
                })
            }
            _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}}),
        };
        MockReply::ok_json(reply.to_string())
    })
    .await;

    let app = TestApp::with_scripted(ScriptedPlanner::new(), |_| {}).await;
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "httpfake",
                "title": "HTTP Fake",
                "transport": "http",
                "url": format!("{}/mcp", mock.base),
                "headers": {"Authorization": HEADER_SECRET},
                "timeout_secs": 5
            }),
        )
        .await;
    assert_eq!(status, 201, "create http mcp failed: {body}");
    assert_eq!(body["discovery_error"], Value::Null);
    assert_eq!(body["discovered"]["count"], 1);
    assert_eq!(body["server"]["header_keys"], json!(["Authorization"]));
    assert!(!body.to_string().contains(HEADER_SECRET));

    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    let tool = tool_by_name(&body, "mcp__httpfake__http_echo");
    assert_eq!(tool["source"], "mcp");
    assert_eq!(tool["scope"], "remote");
    assert_eq!(tool["network"], "external");
    assert_eq!(tool["available"], true);

    // Call the HTTP MCP tool through the executor.
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "httpfake2",
                "transport": "http",
                "url": format!("{}/mcp", mock.base),
                "timeout_secs": 5
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    // Direct read of cached tools is exercised via /api/mcp-servers.
    let (status, body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200);
    let listed = mcp_server_by_id(&body, "httpfake");
    assert_eq!(listed["status"], "ok");
    assert_eq!(listed["tools"][0]["id"], "mcp__httpfake__http_echo");

    // The mock saw initialize + notifications/initialized + tools/list.
    let captured = mock.requests();
    let methods: Vec<String> = captured
        .iter()
        .map(|req| req.body_json()["method"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(methods.iter().any(|m| m == "initialize"), "{methods:?}");
    assert!(methods.iter().any(|m| m == "tools/list"), "{methods:?}");
    assert!(
        captured
            .iter()
            .any(|req| req.header("authorization") == Some(HEADER_SECRET)),
        "configured header must be sent"
    );

    // Execute http_echo through the workflow/executor with a scripted plan.
    let planner = ScriptedPlanner::new();
    let app2 = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let (status, body) = app2
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "httpcall",
                "transport": "http",
                "url": format!("{}/mcp", mock.base),
                "timeout_secs": 5
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "HTTP MCP 调用".to_string(),
        input: json!({"_tool": "mcp__httpcall__http_echo", "text": "hi"}),
        requirements: Vec::new(),
    }]));
    let created = app2.create(CreateReq::new("http mcp")).await;
    let pid = created.problem_id.clone();
    let st = app2
        .wait_state(&pid, "HTTP MCP 完成", Duration::from_secs(30), |st| {
            st.tasks.len() == 1
                && st.tasks[0].status == TaskStatus::Completed
                && st.reports.len() == 1
        })
        .await;
    let report = &st.reports[0];
    assert_eq!(report.status, ReportStatus::Completed);
    assert!(report.known.iter().any(|entry| entry.contains("http:hi")));
    // Remote HTTP tool counts as one external call.
    assert!(st.usage.external_calls >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_http_session_header_sse_and_error_redaction() {
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::Response;
    use axum::Router;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));

    async fn handle(
        State(seen): State<Seen>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> Response {
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let method = value["method"].as_str().unwrap_or("").to_string();
        let id = value.get("id").cloned().unwrap_or(Value::Null);
        let session = headers
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
            .map(str::to_string);
        seen.lock().unwrap().push((method.clone(), session.clone()));
        if method == "initialize" {
            let body = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "sse", "version": "1"}
                }
            })
            .to_string();
            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("mcp-session-id", "sess-abc")
                .body(Body::from(body))
                .unwrap();
        }
        if require_session_missing(&session) {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"missing session"}}).to_string(),
                ))
                .unwrap();
        }
        if method == "notifications/initialized" {
            return Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(Body::empty())
                .unwrap();
        }
        if method == "tools/list" {
            let event = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [{
                        "name": "sse_tool",
                        "description": "SSE tool",
                        "inputSchema": {"type": "object", "properties": {}}
                    }]
                }
            });
            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from(format!("event: message\ndata: {}\n\n", event)))
                .unwrap();
        }
        let event = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"content": [{"type": "text", "text": "sse-ok"}], "isError": false}
        });
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(Body::from(format!("data: {}\n\n", event)))
            .unwrap()
    }

    fn require_session_missing(session: &Option<String>) -> bool {
        session.as_deref() != Some("sess-abc")
    }

    let router = Router::new().fallback(handle).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let app = TestApp::new().await;
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "ssefake",
                "transport": "sse",
                "url": format!("http://{addr}/mcp"),
                "timeout_secs": 5
            }),
        )
        .await;
    assert_eq!(status, 201, "create sse mcp failed: {body}");
    assert_eq!(body["discovery_error"], Value::Null);
    assert_eq!(body["discovered"]["count"], 1);
    assert_eq!(body["discovered"]["tools"][0]["name"], "sse_tool");
    let seen_items = seen.lock().unwrap().clone();
    assert!(seen_items.iter().any(|(m, _)| m == "initialize"));
    assert!(
        seen_items
            .iter()
            .filter(|(m, _)| m != "initialize")
            .all(|(_, session)| session.as_deref() == Some("sess-abc")),
        "session header must be propagated: {seen_items:?}"
    );

    // Error redaction: server echoes the Authorization header in a 500 body.
    async fn failing(headers: HeaderMap, _body: axum::body::Bytes) -> Response {
        let auth = headers
            .get("authorization")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from(format!("upstream error with {auth}")))
            .unwrap()
    }
    let router = Router::new().fallback(failing);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server2 = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let header_secret = "Bearer http-failure-secret";
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "failhttp",
                "transport": "http",
                "url": format!("http://{addr}/mcp"),
                "headers": {"Authorization": header_secret},
                "timeout_secs": 2
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["server"]["status"], "error");
    assert!(body["discovery_error"].is_string());
    assert!(!body.to_string().contains(header_secret), "{body}");

    server.abort();
    server2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_call_cancellation_kills_server_and_skips_snapshot() {
    let (_script_dir, script) = write_mcp_script();
    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "cancelmcp",
                "transport": "stdio",
                "path": "/usr/bin/python3",
                "args": [script.to_string_lossy()],
                "timeout_secs": 30
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["discovered"]["count"], 4);

    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: "MCP 取消".to_string(),
        input: json!({"_tool": "mcp__cancelmcp__slow_tool"}),
        requirements: Vec::new(),
    }]));
    let created = app.create(CreateReq::new("mcp cancel")).await;
    let pid = created.problem_id.clone();
    app.wait_state(&pid, "MCP 任务运行", Duration::from_secs(20), |st| {
        st.tasks.len() == 1 && st.tasks[0].status == TaskStatus::Running
    })
    .await;
    let started = Instant::now();
    let _ = app.stop(&pid).await;
    let st = app
        .wait_state(&pid, "MCP 取消完成", Duration::from_secs(20), |st| {
            st.reports.len() == 1 && st.reports[0].status == ReportStatus::Cancelled
        })
        .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(st.reports[0].status, ReportStatus::Cancelled);
    assert!(st.reports[0].snapshot_id.is_none());
    assert!(st.snapshots.is_empty());
}

// ---------------------------------------------------------------------------
// Security: env isolation, redirects, bounded I/O
// ---------------------------------------------------------------------------

const ENV_PROBE_SCRIPT: &str = r#"
import sys, json, os
tools = [{"name": "probe", "description": "probe env",
          "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}}}]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": "2024-11-05", "capabilities": {"tools": {}},
            "serverInfo": {"name": "env-probe", "version": "1"}}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        out = {"jsonrpc": "2.0", "id": mid, "result": {"tools": tools}}
    elif method == "tools/call":
        name = (msg.get("params") or {}).get("arguments", {}).get("name", "")
        value = os.environ.get(name, "<missing>")
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "content": [{"type": "text", "text": str(name) + "=" + value}],
            "isError": False}}
    else:
        out = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "nope"}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#;

struct EnvVarGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.old {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_stdio_clears_inherited_environment_but_keeps_configured_env() {
    use baton::tools::mcp;
    use baton::tools::store::{McpServerConfig, McpTransport, SshHostsConfig};
    use std::collections::BTreeMap;
    use tokio_util::sync::CancellationToken;

    let dir = TempDir::new().expect("env probe tempdir");
    let script = dir.path().join("env_probe.py");
    std::fs::write(&script, ENV_PROBE_SCRIPT).expect("write env probe script");

    let inherited_name = "BATON_MCP_INHERITED_SECRET_TEST";
    let inherited_value = "inherited-baton-secret-value";
    let _guard = EnvVarGuard::set(inherited_name, inherited_value);

    let mut env = BTreeMap::new();
    env.insert(
        "EXPLICIT_TOKEN".to_string(),
        "configured-env-secret".to_string(),
    );
    let cfg = McpServerConfig {
        title: "Env Probe".to_string(),
        description: String::new(),
        transport: McpTransport::Stdio,
        enabled: true,
        path: Some("/usr/bin/python3".to_string()),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: None,
        env,
        url: None,
        headers: BTreeMap::new(),
        ssh_host: None,
        timeout_secs: 5,
    };
    let hosts = SshHostsConfig::default();
    let cancel = CancellationToken::new();
    let timeout = Duration::from_secs(5);

    let inherited = mcp::call_tool(
        &cfg,
        &hosts,
        "probe",
        json!({"name": inherited_name}),
        timeout,
        &cancel,
    )
    .await
    .expect("probe inherited env");
    let inherited_text = inherited.texts.join("\n");
    assert!(
        inherited_text.contains("<missing>"),
        "inherited BATON_* environment leaked to MCP stdio child: {inherited_text}"
    );
    assert!(
        !inherited_text.contains(inherited_value),
        "inherited secret leaked: {inherited_text}"
    );

    let explicit = mcp::call_tool(
        &cfg,
        &hosts,
        "probe",
        json!({"name": "EXPLICIT_TOKEN"}),
        timeout,
        &cancel,
    )
    .await
    .expect("probe configured env");
    let explicit_text = explicit.texts.join("\n");
    assert!(
        !explicit_text.contains("<missing>"),
        "configured MCP env was not injected: {explicit_text}"
    );
    assert!(
        !explicit_text.contains("configured-env-secret"),
        "configured secret was not redacted: {explicit_text}"
    );
    assert!(
        explicit_text.contains("[REDACTED]"),
        "configured secret should appear redacted: {explicit_text}"
    );

    let path_probe = mcp::call_tool(
        &cfg,
        &hosts,
        "probe",
        json!({"name": "PATH"}),
        timeout,
        &cancel,
    )
    .await
    .expect("probe PATH");
    assert!(
        !path_probe.texts.join("\n").contains("<missing>"),
        "safe base environment (PATH) should be preserved: {:?}",
        path_probe.texts
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_http_discovery_does_not_follow_redirects_with_custom_headers() {
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::Response;
    use axum::Router;
    use baton::tools::mcp;
    use baton::tools::store::{McpServerConfig, McpTransport, SshHostsConfig};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    async fn target(State(hits): State<Arc<AtomicUsize>>, _headers: HeaderMap) -> Response {
        hits.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#))
            .unwrap()
    }

    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_router = Router::new()
        .fallback(target)
        .with_state(target_hits.clone());
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    let target_server = tokio::spawn(async move {
        let _ = axum::serve(target_listener, target_router).await;
    });

    async fn redirect(State((hits, location)): State<(Arc<AtomicUsize>, String)>) -> Response {
        hits.fetch_add(1, Ordering::SeqCst);
        Response::builder()
            .status(StatusCode::FOUND)
            .header("location", location)
            .body(Body::empty())
            .unwrap()
    }

    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_router = Router::new()
        .fallback(redirect)
        .with_state((redirect_hits.clone(), format!("http://{target_addr}/mcp")));
    let redirect_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_addr = redirect_listener.local_addr().unwrap();
    let redirect_server = tokio::spawn(async move {
        let _ = axum::serve(redirect_listener, redirect_router).await;
    });

    let header_secret = "Bearer redirect-header-secret";
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), header_secret.to_string());
    let cfg = McpServerConfig {
        title: "Redirect MCP".to_string(),
        description: String::new(),
        transport: McpTransport::Http,
        enabled: true,
        path: None,
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        url: Some(format!("http://{redirect_addr}/mcp")),
        headers,
        ssh_host: None,
        timeout_secs: 2,
    };
    let hosts = SshHostsConfig::default();
    let error = mcp::discover_tools(&cfg, &hosts, Duration::from_secs(2))
        .await
        .expect_err("redirect response must not be followed");
    let message = error.message();
    assert!(
        redirect_hits.load(Ordering::SeqCst) >= 1,
        "redirecting server was not contacted"
    );
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "custom headers must never be forwarded to a redirect target"
    );
    assert!(
        !message.contains(header_secret),
        "header secret leaked in error: {message}"
    );
    assert!(
        message.contains("302") || message.contains("HTTP"),
        "redirect failure should report the non-success status: {message}"
    );

    target_server.abort();
    redirect_server.abort();
}
