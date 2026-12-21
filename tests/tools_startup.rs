//! Startup MCP discovery from pre-existing tools.toml.

mod common;

use common::*;
use tempfile::TempDir;

const STARTUP_MCP: &str = r#"
import sys, json
tools = [{"name": "start_tool", "description": "startup tool",
          "inputSchema": {"type": "object", "properties": {}}}]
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
            "serverInfo": {"name": "startup", "version": "1"}}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        out = {"jsonrpc": "2.0", "id": mid, "result": {"tools": tools}}
    else:
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "content": [{"type": "text", "text": "startup-ok"}], "isError": False}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn startup_discovers_enabled_mcp_servers_from_tools_toml() {
    let dir = TempDir::new().expect("startup tempdir");
    let script = dir.path().join("startup_mcp.py");
    std::fs::write(&script, STARTUP_MCP).expect("write script");
    let tools_path = dir.path().join("tools.toml");
    let ssh_path = dir.path().join("ssh_hosts.toml");
    let escaped_script = script.display().to_string().replace('\\', "\\\\");
    std::fs::write(
        &tools_path,
        format!(
            r#"
[mcp_servers.startup]
title = "Startup MCP"
transport = "stdio"
path = "/usr/bin/python3"
args = ["{escaped_script}"]
timeout_secs = 5

[mcp_servers.unreachable]
title = "Unreachable"
transport = "stdio"
path = "/nonexistent/baton-startup-mcp"
timeout_secs = 1
"#
        ),
    )
    .expect("write tools.toml");

    let old_tools = std::env::var("BATON_TOOLS_CONFIG").ok();
    let old_ssh = std::env::var("BATON_SSH_HOSTS_CONFIG").ok();
    std::env::set_var("BATON_TOOLS_CONFIG", &tools_path);
    std::env::set_var("BATON_SSH_HOSTS_CONFIG", &ssh_path);
    let app = TestApp::new().await;

    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200, "{body}");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"mcp__startup__start_tool"), "{names:?}");
    let tool = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "mcp__startup__start_tool")
        .unwrap();
    assert_eq!(tool["available"], true);
    assert_eq!(tool["source"], "mcp");

    let (status, body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200);
    let servers = body["servers"].as_array().unwrap();
    let startup = servers
        .iter()
        .find(|server| server["id"] == "startup")
        .unwrap();
    assert_eq!(startup["status"], "ok");
    let unreachable = servers
        .iter()
        .find(|server| server["id"] == "unreachable")
        .unwrap();
    assert_eq!(unreachable["status"], "error");
    assert!(unreachable["error"].is_string());

    match old_tools {
        Some(value) => std::env::set_var("BATON_TOOLS_CONFIG", value),
        None => std::env::remove_var("BATON_TOOLS_CONFIG"),
    }
    match old_ssh {
        Some(value) => std::env::set_var("BATON_SSH_HOSTS_CONFIG", value),
        None => std::env::remove_var("BATON_SSH_HOSTS_CONFIG"),
    }
}
