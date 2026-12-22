//! Tool/SSH config storage tests: separate files, 0600, env path overrides.

mod common;

use common::*;
use serde_json::{json, Value};
use tempfile::TempDir;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tools_and_ssh_config_paths_env_override_and_0600() {
    let dir = TempDir::new().expect("storage tempdir");
    let tools_path = dir.path().join("custom-tools.toml");
    let ssh_path = dir.path().join("custom-ssh.toml");
    std::fs::write(
        &tools_path,
        r#"
[settings]
disabled_builtins = ["dialogue"]

[cli_tools.preset]
title = "Preset 工具"
description = "从文件加载的预设工具"
scope = "local"
path = "/bin/echo"
args_template = "hello {text}"
timeout_secs = 15
tags = ["preset"]
"#,
    )
    .expect("write preset tools.toml");

    let old_tools = std::env::var("BATON_TOOLS_CONFIG").ok();
    let old_ssh = std::env::var("BATON_SSH_HOSTS_CONFIG").ok();
    std::env::set_var("BATON_TOOLS_CONFIG", &tools_path);
    std::env::set_var("BATON_SSH_HOSTS_CONFIG", &ssh_path);

    let app = TestApp::new().await;
    let data_dir = app.data_dir().to_path_buf();

    // Startup loads the override file.
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["settings"]["disabled_builtins"], json!(["dialogue"]));
    let preset = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "preset")
        .expect("preset tool loaded");
    assert_eq!(preset["source"], "cli");
    assert_eq!(preset["path"], "/bin/echo");
    assert_eq!(preset["args_template"], "hello {text}");
    assert_eq!(preset["tags"], json!(["preset"]));
    let dialogue = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "dialogue")
        .unwrap();
    assert_eq!(dialogue["enabled"], false);

    // Mutations write to the override files, not next to config.toml.
    let (status, body) = app
        .post_json_raw(
            "/api/tools",
            &json!({
                "name": "created",
                "title": "Created",
                "description": "created via API",
                "scope": "local",
                "path": "/bin/true",
                "args_template": ""
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let tools_text = std::fs::read_to_string(&tools_path).expect("override tools file");
    assert!(tools_text.contains("[cli_tools.preset]"), "{tools_text}");
    assert!(tools_text.contains("[cli_tools.created]"), "{tools_text}");
    assert!(tools_text.contains("disabled_builtins = [\"dialogue\"]"));
    assert!(
        !data_dir.join("tools.toml").exists(),
        "tools.toml must not be written next to config.toml when overridden"
    );

    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({
                "id": "devbox",
                "host": "192.0.2.10",
                "user": "cta",
                "password": "secret-pass"
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let ssh_text = std::fs::read_to_string(&ssh_path).expect("override ssh file");
    assert!(ssh_text.contains("[hosts.devbox]"), "{ssh_text}");
    assert!(ssh_text.contains("secret-pass"));
    assert!(
        !data_dir.join("ssh_hosts.toml").exists(),
        "ssh_hosts.toml must not be written next to config.toml when overridden"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&tools_path, &ssh_path] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} must be 0600", path.display());
        }
    }

    // Tool list reflects both file-loaded and runtime-created tools; no secret.
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 11);
    assert!(!body.to_string().contains("secret-pass"));
    let (status, body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(status, 200);
    assert!(!body.to_string().contains("secret-pass"));
    let (status, body): (u16, Value) = app.get_raw("/api/tools/export").await;
    assert_eq!(status, 200);
    assert!(!body.to_string().contains("secret-pass"));

    // Restore env.
    match old_tools {
        Some(value) => std::env::set_var("BATON_TOOLS_CONFIG", value),
        None => std::env::remove_var("BATON_TOOLS_CONFIG"),
    }
    match old_ssh {
        Some(value) => std::env::set_var("BATON_SSH_HOSTS_CONFIG", value),
        None => std::env::remove_var("BATON_SSH_HOSTS_CONFIG"),
    }
}
