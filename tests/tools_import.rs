//! Import/export/import-prompt tests, conflict policies, Claude Desktop
//! mcpServers compatibility and secret redaction.

mod common;

use baton::tools::store::{ssh_hosts_config_path, tools_config_path};
use common::*;
use serde_json::{json, Value};
use tempfile::TempDir;

const IMPORT_MCP_SCRIPT: &str = r#"
import sys, json
tools = [{"name": "ping", "description": "returns pong",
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
            "serverInfo": {"name": "import-fake", "version": "1"}}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        out = {"jsonrpc": "2.0", "id": mid, "result": {"tools": tools}}
    elif method == "tools/call":
        out = {"jsonrpc": "2.0", "id": mid, "result": {
            "content": [{"type": "text", "text": "pong"}], "isError": False}}
    else:
        out = {"jsonrpc": "2.0", "id": mid, "result": {}}
    sys.stdout.write(json.dumps(out) + "\n")
    sys.stdout.flush()
"#;

fn tool_by_name<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["tools"]
        .as_array()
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_export_prompt_conflicts_and_secret_redaction() {
    let script_dir = TempDir::new().expect("script tempdir");
    let script_path = script_dir.path().join("import_mcp.py");
    std::fs::write(&script_path, IMPORT_MCP_SCRIPT).expect("write script");

    let app = TestApp::new().await;
    let config_tools_path = tools_config_path(&app.state.config);
    let ssh_path = ssh_hosts_config_path(&app.state.config);

    const HOST_PASSWORD: &str = "import-host-password-secret";
    const HOST_SUDO: &str = "import-host-sudo-secret";
    const ENV_SECRET: &str = "env-secret-xyz";
    const HEADER_SECRET: &str = "Bearer header-secret-xyz";

    // Seed an SSH host, a remote CLI tool and a disabled MCP server.
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({
                "id": "hostold",
                "title": "Old Host",
                "host": "192.0.2.10",
                "user": "cta",
                "password": HOST_PASSWORD,
                "sudo_password": HOST_SUDO
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let (status, body) = app
        .post_json_raw(
            "/api/tools",
            &json!({
                "name": "scanner",
                "title": "Scanner",
                "description": "scan target",
                "scope": "remote",
                "path": "/usr/bin/scanner",
                "args_template": "{target}",
                "ssh_host": "hostold",
                "timeout_secs": 20,
                "tags": ["remote"]
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "mcpexisting",
                "title": "Existing MCP",
                "transport": "stdio",
                "path": "/nonexistent/mcp",
                "enabled": false,
                "env": {"API_KEY": ENV_SECRET},
                "headers": {"Authorization": HEADER_SECRET}
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    // ---- import prompt ----
    let (status, body) = app.get_raw("/api/tools/import-prompt").await;
    assert_eq!(status, 200);
    let prompt = body["prompt"].as_str().expect("prompt string");
    for needle in [
        "baton-tools/v1",
        "cli_tools",
        "ssh_hosts",
        "mcp_servers",
        "mcpServers",
        "args_template",
        "{field}",
        "checksec",
        "sqlmap",
        "gdb",
        "IDA",
        "Markdown",
        "不要输出任何密码",
    ] {
        assert!(prompt.contains(needle), "prompt missing {needle}");
    }
    assert!(!prompt.contains(HOST_PASSWORD));
    assert!(!prompt.contains(ENV_SECRET));

    // ---- export contains no secrets ----
    let (status, exported) = app.get_raw("/api/tools/export").await;
    assert_eq!(status, 200, "{exported}");
    assert_eq!(exported["schema"], "baton-tools/v1");
    assert_eq!(exported["ssh_hosts"].as_array().unwrap().len(), 1);
    let host_export = &exported["ssh_hosts"][0];
    assert_eq!(host_export["id"], "hostold");
    assert_eq!(host_export["host"], "192.0.2.10");
    for key in ["password", "sudo_password", "key_passphrase"] {
        assert!(host_export.get(key).is_none(), "export leaked {key}");
    }
    let cli_export = &exported["cli_tools"][0];
    assert_eq!(cli_export["name"], "scanner");
    assert_eq!(cli_export["scope"], "remote");
    assert_eq!(cli_export["ssh_host"], "hostold");
    assert_eq!(cli_export["tags"], json!(["remote"]));
    let mcp_export = &exported["mcp_servers"][0];
    assert_eq!(mcp_export["id"], "mcpexisting");
    assert_eq!(mcp_export["env_keys"], json!(["API_KEY"]));
    assert_eq!(mcp_export["header_keys"], json!(["Authorization"]));
    assert!(mcp_export.get("env").is_none());
    assert!(mcp_export.get("headers").is_none());
    let exported_text = exported.to_string();
    for secret in [HOST_PASSWORD, HOST_SUDO, ENV_SECRET, HEADER_SECRET] {
        assert!(!exported_text.contains(secret), "export leaked {secret}");
    }

    // Capture files before dry-run.
    let tools_before = std::fs::read_to_string(&config_tools_path).unwrap_or_default();
    let ssh_before = std::fs::read_to_string(&ssh_path).unwrap_or_default();

    // ---- dry-run with skip + invalid item ----
    let import_payload = json!({
        "schema": "baton-tools/v1",
        "dry_run": true,
        "conflict": "skip",
        "ssh_hosts": [
            {"id": "hostold", "host": "192.0.2.99", "user": "x"},
            {"id": "hostnew", "title": "New Host", "host": "192.0.2.50", "user": "cta",
             "password": "import-host-secret-new"}
        ],
        "cli_tools": [
            {"name": "scanner", "title": "Dup", "description": "dup", "scope": "local", "path": "/bin/true"},
            {"name": "newtool", "title": "新工具", "description": "新工具描述", "scope": "local",
             "path": "/bin/echo", "args_template": "{text}", "tags": ["x", "y"]},
            {"name": "BadName", "title": "bad", "description": "bad", "scope": "local", "path": "/bin/true"}
        ],
        "mcp_servers": [
            {"id": "mcpexisting", "transport": "stdio", "path": "/nonexistent"},
            {"id": "mcpnew", "title": "New MCP", "transport": "stdio", "path": "/usr/bin/python3",
             "args": [script_path.to_string_lossy()], "timeout_secs": 2}
        ]
    });
    let (status, body) = app
        .post_json_raw("/api/tools/import", &import_payload)
        .await;
    assert_eq!(status, 200, "dry-run import failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["dry_run"], true);
    let summary = &body["summary"];
    assert_eq!(summary["ssh_hosts"]["created"], 1);
    assert_eq!(summary["ssh_hosts"]["updated"], 0);
    assert_eq!(summary["ssh_hosts"]["skipped"], 1);
    assert_eq!(summary["ssh_hosts"]["errors"], json!([]));
    assert_eq!(summary["cli_tools"]["created"], 1);
    assert_eq!(summary["cli_tools"]["updated"], 0);
    assert_eq!(summary["cli_tools"]["skipped"], 1);
    assert_eq!(summary["cli_tools"]["errors"].as_array().unwrap().len(), 1);
    assert_eq!(summary["cli_tools"]["errors"][0]["index"], 2);
    assert_eq!(summary["cli_tools"]["errors"][0]["id"], "BadName");
    assert!(summary["cli_tools"]["errors"][0]["message"].is_string());
    assert_eq!(summary["mcp_servers"]["created"], 1);
    assert_eq!(summary["mcp_servers"]["skipped"], 1);
    assert_eq!(body["warnings"], json!([]));

    // dry-run must not change state or files.
    assert_eq!(
        std::fs::read_to_string(&config_tools_path).unwrap_or_default(),
        tools_before
    );
    assert_eq!(
        std::fs::read_to_string(&ssh_path).unwrap_or_default(),
        ssh_before
    );
    let (_, tools_body) = app.get_raw("/api/tools").await;
    assert!(tools_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["name"] != "newtool"));
    assert!(tools_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| tool["name"] != "mcp__mcpnew__ping"));
    let (_, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(hosts_body["count"], 1);

    // ---- actual import (skip) ----
    let mut actual = import_payload.clone();
    actual["dry_run"] = json!(false);
    let (status, body) = app.post_json_raw("/api/tools/import", &actual).await;
    assert_eq!(status, 200, "import failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["dry_run"], false);
    assert_eq!(body["summary"]["ssh_hosts"]["created"], 1);
    assert_eq!(body["summary"]["ssh_hosts"]["skipped"], 1);
    assert_eq!(body["summary"]["cli_tools"]["created"], 1);
    assert_eq!(body["summary"]["cli_tools"]["skipped"], 1);
    assert_eq!(body["summary"]["mcp_servers"]["created"], 1);
    assert_eq!(body["summary"]["mcp_servers"]["skipped"], 1);
    assert_eq!(body["warnings"], json!([]));

    let (status, tools_body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    let newtool = tool_by_name(&tools_body, "newtool");
    assert_eq!(newtool["source"], "cli");
    assert_eq!(newtool["path"], "/bin/echo");
    assert_eq!(newtool["tags"], json!(["x", "y"]));
    let mcp_tool = tool_by_name(&tools_body, "mcp__mcpnew__ping");
    assert_eq!(mcp_tool["source"], "mcp");
    assert_eq!(mcp_tool["available"], true);
    assert!(!tools_body.to_string().contains(ENV_SECRET));
    let (_, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(hosts_body["count"], 2);
    let new_host = hosts_body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["id"] == "hostnew")
        .unwrap();
    assert_eq!(new_host["password_configured"], true);
    assert!(!hosts_body.to_string().contains("import-host-secret-new"));
    #[cfg(unix)]
    {
        assert_mode_600(&config_tools_path);
        assert_mode_600(&ssh_path);
    }

    // ---- overwrite conflict updates tools/hosts/servers, preserving secrets ----
    let overwrite_payload = json!({
        "schema": "baton-tools/v1",
        "conflict": "overwrite",
        "ssh_hosts": [
            {"id": "hostold", "title": "Host v2", "host": "192.0.2.88", "user": "cta2"}
        ],
        "cli_tools": [
            {"name": "scanner", "title": "Scanner v2", "description": "desc2", "scope": "remote",
             "path": "/usr/bin/scanner2", "args_template": "--t {target}", "ssh_host": "hostold",
             "timeout_secs": 33}
        ],
        "mcp_servers": [
            {"id": "mcpexisting", "title": "Existing v2", "transport": "stdio",
             "path": "/nonexistent/mcp2", "enabled": false}
        ]
    });
    let (status, body) = app
        .post_json_raw("/api/tools/import", &overwrite_payload)
        .await;
    assert_eq!(status, 200, "overwrite import failed: {body}");
    assert_eq!(body["summary"]["ssh_hosts"]["updated"], 1);
    assert_eq!(body["summary"]["cli_tools"]["updated"], 1);
    assert_eq!(body["summary"]["mcp_servers"]["updated"], 1);
    let (_, tools_body) = app.get_raw("/api/tools").await;
    let scanner = tool_by_name(&tools_body, "scanner");
    assert_eq!(scanner["title"], "Scanner v2");
    assert_eq!(scanner["path"], "/usr/bin/scanner2");
    assert_eq!(scanner["timeout_secs"], 33);
    let (_, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    let host = hosts_body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["id"] == "hostold")
        .unwrap();
    assert_eq!(host["title"], "Host v2");
    assert_eq!(host["host"], "192.0.2.88");
    assert_eq!(host["password_configured"], true, "overwrite kept password");
    assert_eq!(
        host["sudo_password_configured"], true,
        "overwrite kept sudo"
    );
    let (_, servers_body) = app.get_raw("/api/mcp-servers").await;
    let server = servers_body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["id"] == "mcpexisting")
        .unwrap();
    assert_eq!(server["title"], "Existing v2");
    assert_eq!(server["env_keys"], json!(["API_KEY"]), "overwrite kept env");
    assert_eq!(server["header_keys"], json!(["Authorization"]));
    assert!(!servers_body.to_string().contains(ENV_SECRET));

    // ---- rename conflict adds -2 suffixes ----
    let rename_payload = json!({
        "schema": "baton-tools/v1",
        "conflict": "rename",
        "ssh_hosts": [
            {"id": "hostold", "host": "192.0.2.77", "user": "cta"}
        ],
        "cli_tools": [
            {"name": "scanner", "title": "Scanner copy", "description": "copy",
             "scope": "local", "path": "/bin/true"}
        ],
        "mcp_servers": [
            {"id": "mcpexisting", "transport": "stdio", "path": "/nonexistent/mcp3", "enabled": false}
        ]
    });
    let (status, body) = app
        .post_json_raw("/api/tools/import", &rename_payload)
        .await;
    assert_eq!(status, 200, "rename import failed: {body}");
    assert_eq!(
        body["summary"]["ssh_hosts"]["renamed"],
        json!(["hostold-2"])
    );
    assert_eq!(
        body["summary"]["cli_tools"]["renamed"],
        json!(["scanner-2"])
    );
    assert_eq!(
        body["summary"]["mcp_servers"]["renamed"],
        json!(["mcpexisting-2"])
    );
    assert_eq!(body["summary"]["cli_tools"]["created"], 1);
    let (_, tools_body) = app.get_raw("/api/tools").await;
    assert_eq!(
        tool_by_name(&tools_body, "scanner-2")["title"],
        "Scanner copy"
    );
    let (_, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    assert!(hosts_body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|host| host["id"] == "hostold-2"));
    let (_, servers_body) = app.get_raw("/api/mcp-servers").await;
    assert!(servers_body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|server| server["id"] == "mcpexisting-2"));

    // ---- Claude Desktop mcpServers import ----
    let claude_secret = "claude-env-secret-value";
    let (status, body) = app
        .post_json_raw(
            "/api/tools/import",
            &json!({
                "mcpServers": {
                    "claudefs": {
                        "command": "/nonexistent/baton-claude-fs",
                        "args": ["--flag"],
                        "env": {"TOKEN": claude_secret}
                    }
                }
            }),
        )
        .await;
    assert_eq!(status, 200, "claude import failed: {body}");
    assert_eq!(body["summary"]["mcp_servers"]["created"], 1);
    assert_eq!(body["summary"]["mcp_servers"]["errors"], json!([]));
    assert_eq!(body["warnings"].as_array().unwrap().len(), 1);
    assert!(!body.to_string().contains(claude_secret));
    let (_, servers_body) = app.get_raw("/api/mcp-servers").await;
    let claude = servers_body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["id"] == "claudefs")
        .expect("claude server imported");
    assert_eq!(claude["transport"], "stdio");
    assert_eq!(claude["path"], "/nonexistent/baton-claude-fs");
    assert_eq!(claude["args"], json!(["--flag"]));
    assert_eq!(claude["env_keys"], json!(["TOKEN"]));
    assert_eq!(claude["env_configured"], true);
    assert!(!servers_body.to_string().contains(claude_secret));

    // ---- malformed import requests ----
    let (status, body) = app.post_json_raw("/api/tools/import", &json!([])).await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_import");
    let (status, body) = app
        .post_json_raw("/api/tools/import", &json!({"schema": "other"}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_import");
    let (status, body) = app
        .post_json_raw("/api/tools/import", &json!({"schema": "baton-tools/v1"}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_import");
    let (status, body) = app
        .post_json_raw("/api/tools/import", &json!({"cli_tools": "nope"}))
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_import");
    let (status, body) = app
        .post_json_raw(
            "/api/tools/import",
            &json!({"conflict": "bad", "cli_tools": []}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_import");
    let resp = app
        .client
        .post(format!("{}/api/tools/import", app.base))
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(err_code(&body), "invalid_import");

    // ---- final export still contains no secret ----
    let (status, exported) = app.get_raw("/api/tools/export").await;
    assert_eq!(status, 200);
    let text = exported.to_string();
    for secret in [
        HOST_PASSWORD,
        HOST_SUDO,
        ENV_SECRET,
        HEADER_SECRET,
        claude_secret,
        "import-host-secret-new",
    ] {
        assert!(!text.contains(secret), "final export leaked {secret}");
    }
}

async fn assert_import_secrets_preserved(
    app: &TestApp,
    label: &str,
    host_password: &str,
    host_key_pass: &str,
    host_sudo: &str,
    env_secret: &str,
    header_secret: &str,
) {
    let (status, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(status, 200, "{label}: {hosts_body}");
    let host = hosts_body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["id"] == "blankhost")
        .unwrap_or_else(|| panic!("{label}: host missing: {hosts_body}"));
    assert_eq!(
        host["password_configured"], true,
        "{label}: old host password must be preserved"
    );
    assert_eq!(
        host["key_passphrase_configured"], true,
        "{label}: old key passphrase must be preserved"
    );
    assert_eq!(
        host["sudo_password_configured"], true,
        "{label}: old sudo password must be preserved"
    );
    assert!(!hosts_body.to_string().contains(host_password));
    assert!(!hosts_body.to_string().contains(host_key_pass));
    assert!(!hosts_body.to_string().contains(host_sudo));

    let (status, servers_body) = app.get_raw("/api/mcp-servers").await;
    assert_eq!(status, 200, "{label}: {servers_body}");
    let server = servers_body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["id"] == "blankmcp")
        .unwrap_or_else(|| panic!("{label}: MCP missing: {servers_body}"));
    assert_eq!(
        server["env_keys"],
        json!(["API_KEY"]),
        "{label}: old MCP env must be preserved"
    );
    assert_eq!(
        server["header_keys"],
        json!(["Authorization"]),
        "{label}: old MCP headers must be preserved"
    );
    assert_eq!(server["env_configured"], true, "{label}");
    assert_eq!(server["headers_configured"], true, "{label}");
    assert!(!servers_body.to_string().contains(env_secret));
    assert!(!servers_body.to_string().contains(header_secret));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_overwrite_preserves_secrets_for_blank_and_empty_objects() {
    let app = TestApp::new().await;
    const HOST_KEY_PASS: &str = "seed-key-passphrase-secret";
    const HOST_SUDO: &str = "seed-sudo-password-secret";
    const HOST_PASSWORD: &str = "seed-host-password-secret";
    const ENV_SECRET: &str = "seed-mcp-env-secret";
    const HEADER_SECRET: &str = "Bearer seed-mcp-header-secret";

    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({
                "id": "blankhost",
                "title": "Blank Host",
                "host": "192.0.2.20",
                "user": "cta",
                "auth": "key",
                "private_key_path": "/home/cta/.ssh/id_test",
                "password": HOST_PASSWORD,
                "key_passphrase": HOST_KEY_PASS,
                "sudo_password": HOST_SUDO
            }),
        )
        .await;
    assert_eq!(status, 201, "seed host failed: {body}");

    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "blankmcp",
                "title": "Blank MCP",
                "transport": "stdio",
                "path": "/nonexistent/mcp",
                "enabled": false,
                "env": {"API_KEY": ENV_SECRET},
                "headers": {"Authorization": HEADER_SECRET}
            }),
        )
        .await;
    assert_eq!(status, 201, "seed mcp failed: {body}");

    // Explicit empty strings and empty objects must keep the old secrets.
    let (status, body) = app
        .post_json_raw(
            "/api/tools/import",
            &json!({
                "schema": "baton-tools/v1",
                "conflict": "overwrite",
                "ssh_hosts": [{
                    "id": "blankhost",
                    "title": "Blank Host v2",
                    "host": "192.0.2.21",
                    "user": "cta",
                    "auth": "key",
                    "private_key_path": "/home/cta/.ssh/id_test",
                    "password": "",
                    "key_passphrase": "",
                    "sudo_password": ""
                }],
                "mcp_servers": [{
                    "id": "blankmcp",
                    "title": "Blank MCP v2",
                    "transport": "stdio",
                    "path": "/nonexistent/mcp",
                    "enabled": false,
                    "env": {},
                    "headers": {}
                }]
            }),
        )
        .await;
    assert_eq!(status, 200, "blank overwrite import failed: {body}");
    assert_eq!(body["summary"]["ssh_hosts"]["updated"], 1);
    assert_eq!(body["summary"]["mcp_servers"]["updated"], 1);
    assert_import_secrets_preserved(
        &app,
        "empty string/object overwrite",
        HOST_PASSWORD,
        HOST_KEY_PASS,
        HOST_SUDO,
        ENV_SECRET,
        HEADER_SECRET,
    )
    .await;

    // Explicit null values are equivalent to missing secrets.
    let (status, body) = app
        .post_json_raw(
            "/api/tools/import",
            &json!({
                "schema": "baton-tools/v1",
                "conflict": "overwrite",
                "ssh_hosts": [{
                    "id": "blankhost",
                    "title": "Blank Host v3",
                    "host": "192.0.2.22",
                    "user": "cta",
                    "auth": "key",
                    "private_key_path": "/home/cta/.ssh/id_test",
                    "password": null,
                    "key_passphrase": null,
                    "sudo_password": null
                }],
                "mcp_servers": [{
                    "id": "blankmcp",
                    "title": "Blank MCP v3",
                    "transport": "stdio",
                    "path": "/nonexistent/mcp",
                    "enabled": false,
                    "env": null,
                    "headers": null
                }]
            }),
        )
        .await;
    assert_eq!(status, 200, "null overwrite import failed: {body}");
    assert_import_secrets_preserved(
        &app,
        "null overwrite",
        HOST_PASSWORD,
        HOST_KEY_PASS,
        HOST_SUDO,
        ENV_SECRET,
        HEADER_SECRET,
    )
    .await;

    let (_, hosts_body) = app.get_raw("/api/ssh-hosts").await;
    let host = hosts_body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["id"] == "blankhost")
        .unwrap();
    assert_eq!(host["title"], "Blank Host v3");
    let (_, servers_body) = app.get_raw("/api/mcp-servers").await;
    let server = servers_body["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["id"] == "blankmcp")
        .unwrap();
    assert_eq!(server["title"], "Blank MCP v3");
}
