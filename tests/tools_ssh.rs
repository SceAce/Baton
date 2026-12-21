//! SSH host management, remote CLI execution over a fake ssh binary, sudo
//! stdin handling and secret redaction tests.

mod common;

use baton::types::*;
use common::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const FAKE_SSH: &str = r#"#!/bin/sh
log="$0.log"
printf '%s\n' "$@" > "$log"
if [ -n "$SSH_ASKPASS" ] && [ -x "$SSH_ASKPASS" ]; then
    printf 'ASKPASS_EXEC=1\n' > "$0.envcheck"
    "$SSH_ASKPASS" "prompt" > "$0.askpass" 2>/dev/null || true
else
    printf 'ASKPASS_EXEC=0\n' > "$0.envcheck"
fi
printf 'REQUIRE=%s\n' "$SSH_ASKPASS_REQUIRE" >> "$0.envcheck"
cat > "$0.stdin"
args="$*"
case "$args" in
    *"echo ok"*)
        printf 'ok\n'
        exit 0
        ;;
    *fail7*)
        printf 'remote-bad\n' >&2
        exit 7
        ;;
    *slowcmd*)
        sleep 30
        exit 0
        ;;
    *"sudo -S"*)
        if [ -s "$0.stdin" ]; then
            printf 'remote-sudo-ok\n'
            exit 0
        else
            printf 'missing-sudo-stdin\n' >&2
            exit 9
        fi
        ;;
    *)
        printf 'remote-ok\n'
        exit 0
        ;;
esac
"#;

const FAKE_SUDO: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$0.log"
cat > "$0.stdin"
printf 'sudo-local-ok\n'
exit 0
"#;

fn write_exec(path: &std::path::Path, content: &str) {
    std::fs::write(path, content).expect("write fake executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake executable");
    }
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

async fn run_custom_task(
    app: &TestApp,
    planner: &std::sync::Arc<ScriptedPlanner>,
    tool: &str,
    input: Value,
) -> ProblemState {
    planner.push_plan(plan_with_tasks(vec![TaskSpec {
        kind: TaskKind::Custom,
        title: format!("运行 {tool}"),
        input,
        requirements: Vec::new(),
    }]));
    let created = app
        .create(CreateReq::new(&format!("ssh task {tool}")))
        .await;
    let pid = created.problem_id;
    app.wait_state(&pid, "SSH 任务结束", Duration::from_secs(30), |st| {
        st.tasks.len() == 1
            && matches!(
                st.tasks[0].status,
                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
            )
            && st.reports.len() == 1
            && st.reports[0].processed_round.is_some()
    })
    .await
}

fn attempt_log_path(app: &TestApp, st: &ProblemState) -> std::path::PathBuf {
    let pid = st.problem.id.clone();
    let aid = st.tasks[0].current_attempt_id.clone().expect("attempt id");
    app.data_dir()
        .join("problems")
        .join(pid)
        .join("attempts")
        .join(aid)
        .join("attempt.log")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ssh_hosts_remote_cli_sudo_secrets_and_failures() {
    let tmp = TempDir::new().expect("ssh test tempdir");
    let fake_ssh = tmp.path().join("fake-ssh.sh");
    write_exec(&fake_ssh, FAKE_SSH);
    let fake_bin = tmp.path().join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let fake_sudo = fake_bin.join("sudo");
    write_exec(&fake_sudo, FAKE_SUDO);
    let old_ssh_bin = std::env::var("BATON_SSH_BIN").ok();
    let old_path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("BATON_SSH_BIN", &fake_ssh);

    let planner = ScriptedPlanner::new();
    let app = TestApp::with_scripted(planner.clone(), |_| {}).await;

    let ssh_log = std::path::PathBuf::from(format!("{}.log", fake_ssh.display()));
    let ssh_stdin = std::path::PathBuf::from(format!("{}.stdin", fake_ssh.display()));
    let ssh_askpass = std::path::PathBuf::from(format!("{}.askpass", fake_ssh.display()));
    let ssh_envcheck = std::path::PathBuf::from(format!("{}.envcheck", fake_ssh.display()));
    let sudo_log = std::path::PathBuf::from(format!("{}.log", fake_sudo.display()));
    let sudo_stdin = std::path::PathBuf::from(format!("{}.stdin", fake_sudo.display()));

    // ---- initial state ----
    let (status, body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 0);
    assert_eq!(body["local_sudo_password_configured"], false);

    // Invalid host creations.
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "Bad", "host": "192.0.2.10", "user": "cta"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_ssh_host");
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "keybad", "host": "192.0.2.10", "user": "cta", "auth": "key"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_ssh_host");
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "local", "host": "192.0.2.10", "user": "cta"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "invalid_ssh_host");

    // ---- create password host ----
    let login_secret = "ssh-login-secret-123";
    let sudo_secret = "ssh-sudo-secret-456";
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({
                "id": "devbox",
                "title": "Devbox",
                "host": "192.0.2.10",
                "port": 2222,
                "user": "cta",
                "auth": "password",
                "password": login_secret,
                "sudo_password": sudo_secret,
                "workdir": "/tmp/baton-work",
                "strict_host_key_checking": "accept-new",
                "enabled": true
            }),
        )
        .await;
    assert_eq!(status, 201, "create host failed: {body}");
    assert_eq!(body["ok"], true);
    let host = &body["host"];
    assert_eq!(host["id"], "devbox");
    assert_eq!(host["host"], "192.0.2.10");
    assert_eq!(host["port"], 2222);
    assert_eq!(host["password_configured"], true);
    assert_eq!(host["sudo_password_configured"], true);
    assert_eq!(host["key_passphrase_configured"], false);
    assert!(!body.to_string().contains(login_secret));
    assert!(!body.to_string().contains(sudo_secret));

    let ssh_hosts_path = baton::tools::store::ssh_hosts_config_path(&app.state.config);
    let ssh_text = std::fs::read_to_string(&ssh_hosts_path).expect("ssh_hosts.toml");
    assert!(ssh_text.contains("[hosts.devbox]"), "{ssh_text}");
    assert!(ssh_text.contains(login_secret));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&ssh_hosts_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Duplicate host.
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "devbox", "host": "192.0.2.10", "user": "cta"}),
        )
        .await;
    assert_eq!(status, 400);
    assert_eq!(err_code(&body), "ssh_host_exists");

    // GET never leaks secrets.
    let (status, body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(status, 200);
    assert_eq!(body["count"], 1);
    assert_eq!(body["hosts"][0]["id"], "devbox");
    assert!(!body.to_string().contains(login_secret));
    assert!(!body.to_string().contains(sudo_secret));

    // Partial update preserves secrets.
    let (status, body) = put_json(
        &app,
        "/api/ssh-hosts/devbox",
        &json!({"title": "Devbox v2"}),
    )
    .await;
    assert_eq!(status, 200, "update host failed: {body}");
    assert_eq!(body["host"]["title"], "Devbox v2");
    assert_eq!(body["host"]["password_configured"], true);
    assert_eq!(body["host"]["sudo_password_configured"], true);

    // Key auth host + clear passphrase.
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({
                "id": "keybox",
                "title": "Keybox",
                "host": "192.0.2.20",
                "port": 22,
                "user": "cta",
                "auth": "key",
                "private_key_path": "~/.ssh/id_ed25519",
                "key_passphrase": "key-pass-secret"
            }),
        )
        .await;
    assert_eq!(status, 201, "create key host failed: {body}");
    assert_eq!(body["host"]["key_passphrase_configured"], true);
    assert_eq!(body["host"]["private_key_path"], "~/.ssh/id_ed25519");
    assert!(!body.to_string().contains("key-pass-secret"));
    let (status, body) = put_json(
        &app,
        "/api/ssh-hosts/keybox",
        &json!({"clear_key_passphrase": true}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["host"]["key_passphrase_configured"], false);

    // ---- local sudo credential ----
    let local_secret = "local-sudo-secret-789";
    let (status, body) = put_json(
        &app,
        "/api/ssh-hosts/local",
        &json!({"sudo_password": local_secret}),
    )
    .await;
    assert_eq!(status, 200, "local sudo failed: {body}");
    assert_eq!(body["local_sudo_password_configured"], true);
    assert!(!body.to_string().contains(local_secret));
    let (status, body) = app.get_raw("/api/ssh-hosts").await;
    assert_eq!(status, 200);
    assert_eq!(body["local_sudo_password_configured"], true);
    assert!(!body.to_string().contains(local_secret));
    let (status, body) = put_json(&app, "/api/ssh-hosts/local", &json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(body["local_sudo_password_configured"], true);

    // ---- POST /api/ssh-hosts/{id}/test ----
    let (status, body) = app
        .post_json_raw("/api/ssh-hosts/devbox/test", &json!({}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["detail"], "ok");
    assert!(body["latency_ms"].is_number());
    let logged_args = std::fs::read_to_string(&ssh_log).expect("fake ssh log");
    let args: Vec<&str> = logged_args.lines().collect();
    assert!(args.contains(&"ConnectTimeout=10"), "{args:?}");
    assert!(args.contains(&"StrictHostKeyChecking=accept-new"));
    assert!(args.contains(&"NumberOfPasswordPrompts=1"));
    assert!(args.contains(&"PreferredAuthentications=password"));
    assert!(args.contains(&"PubkeyAuthentication=no"));
    assert!(args.contains(&"-p"));
    assert!(args.contains(&"2222"));
    assert!(args.contains(&"cta@192.0.2.10"));
    assert!(args.contains(&"echo ok"));
    assert!(!logged_args.contains(login_secret));
    assert!(!logged_args.contains(sudo_secret));
    let envcheck = std::fs::read_to_string(&ssh_envcheck).unwrap();
    assert!(envcheck.contains("ASKPASS_EXEC=1"), "{envcheck}");
    assert!(envcheck.contains("REQUIRE=force"), "{envcheck}");
    let askpass_out = std::fs::read_to_string(&ssh_askpass).unwrap();
    assert_eq!(askpass_out.trim(), login_secret);

    // Key auth test uses -i with expanded path and BatchMode.
    let (status, body) = app
        .post_json_raw("/api/ssh-hosts/keybox/test", &json!({}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true);
    let logged_args = std::fs::read_to_string(&ssh_log).unwrap();
    let home = std::env::var("HOME").unwrap_or_default();
    let expected_key = format!("{home}/.ssh/id_ed25519");
    assert!(logged_args.contains(&expected_key), "{logged_args}");
    assert!(logged_args.contains("IdentitiesOnly=yes"));
    assert!(logged_args.contains("PreferredAuthentications=publickey"));
    assert!(logged_args.contains("BatchMode=yes"));
    let envcheck = std::fs::read_to_string(&ssh_envcheck).unwrap();
    assert!(envcheck.contains("ASKPASS_EXEC=0"), "{envcheck}");

    // ---- create remote/local CLI tools ----
    let remote_tools = [
        json!({
            "name": "remote_scan",
            "title": "远程扫描",
            "description": "通过 SSH 扫描目标",
            "scope": "remote",
            "path": "/usr/bin/scan",
            "args_template": "--target={target} --name {name}",
            "use_sudo": true,
            "ssh_host": "devbox",
            "timeout_secs": 20
        }),
        json!({
            "name": "remote_fail",
            "title": "远程失败",
            "description": "返回非零退出码",
            "scope": "remote",
            "path": "/usr/bin/fail7",
            "ssh_host": "devbox",
            "timeout_secs": 20
        }),
        json!({
            "name": "remote_slow",
            "title": "远程超时",
            "description": "用于超时测试",
            "scope": "remote",
            "path": "/usr/bin/slowcmd",
            "ssh_host": "devbox",
            "timeout_secs": 1
        }),
    ];
    for body in &remote_tools {
        let (status, resp) = app.post_json_raw("/api/tools", body).await;
        assert_eq!(status, 201, "create remote tool failed: {resp}");
    }
    // Host without a password (created before the CLI tool that references it).
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "nopass", "host": "192.0.2.11", "user": "cta"}),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    let (status, resp) = app
        .post_json_raw("/api/tools", &{
            let mut body = remote_tools[0].clone();
            body["name"] = json!("remote_nopass");
            body["ssh_host"] = json!("nopass");
            body["use_sudo"] = json!(false);
            body
        })
        .await;
    assert_eq!(status, 201, "{resp}");

    // Local sudo tool.
    let (status, body) = app
        .post_json_raw(
            "/api/tools",
            &json!({
                "name": "local_sudo",
                "title": "本地 sudo 工具",
                "description": "echo with sudo",
                "scope": "local",
                "path": "/bin/echo",
                "args_template": "hello {name}",
                "use_sudo": true,
                "timeout_secs": 20
            }),
        )
        .await;
    assert_eq!(status, 201, "{body}");

    // Remote tool view metadata.
    let (status, body) = app.get_raw("/api/tools").await;
    assert_eq!(status, 200);
    let remote_scan = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "remote_scan")
        .unwrap();
    assert_eq!(remote_scan["source"], "cli");
    assert_eq!(remote_scan["scope"], "remote");
    assert_eq!(remote_scan["network"], "external");
    assert_eq!(remote_scan["ssh_host"], "devbox");
    assert_eq!(remote_scan["use_sudo"], true);
    assert_eq!(remote_scan["available"], true);

    // ---- execute remote CLI tool with sudo through SSH ----
    let st = run_custom_task(
        &app,
        &planner,
        "remote_scan",
        json!({
            "_tool": "remote_scan",
            "target": "a b'c;$(echo x)",
            "name": "x"
        }),
    )
    .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Completed, "{report:?}");
    assert!(report.known.iter().any(|k| k.contains("remote-sudo-ok")));
    assert!(report.snapshot_id.is_some());
    let report_json = serde_json::to_string(&report).unwrap();
    assert!(!report_json.contains(login_secret));
    assert!(!report_json.contains(sudo_secret));

    let logged_args = std::fs::read_to_string(&ssh_log).unwrap();
    let args: Vec<&str> = logged_args.lines().collect();
    assert!(args.contains(&"cta@192.0.2.10"));
    let remote_command = args.last().copied().unwrap_or("");
    assert!(
        remote_command.contains("mkdir -p '/tmp/baton-work'"),
        "{remote_command}"
    );
    assert!(
        remote_command.contains("cd '/tmp/baton-work' && sudo -S -p '' sh -c"),
        "{remote_command}"
    );
    let rendered_plain = "'/usr/bin/scan' --target='a b'\\''c;$(echo x)' --name 'x'";
    let expected_inner = format!(
        "sudo -S -p '' sh -c {}",
        baton::tools::store::escape_shell_arg(rendered_plain)
    );
    let expected_remote =
        format!("mkdir -p '/tmp/baton-work' && cd '/tmp/baton-work' && {expected_inner}");
    assert_eq!(remote_command, expected_remote);
    assert!(!logged_args.contains(login_secret));
    assert!(!logged_args.contains(sudo_secret));
    let stdin_data = std::fs::read_to_string(&ssh_stdin).unwrap();
    assert_eq!(stdin_data, format!("{sudo_secret}\n"));
    let attempt_log = std::fs::read_to_string(attempt_log_path(&app, &st)).unwrap();
    assert!(attempt_log.contains("[custom_tool]"), "{attempt_log}");
    assert!(attempt_log.contains("remote_scan"));
    assert!(!attempt_log.contains(login_secret));
    assert!(!attempt_log.contains(sudo_secret));
    // No secret leaked anywhere in persisted problem state/logs.
    assert!(scan_dir_for_text(&app.data_dir().join("problems"), login_secret).is_empty());
    assert!(scan_dir_for_text(&app.data_dir().join("problems"), sudo_secret).is_empty());

    // ---- non-zero exit maps to Failed with snapshot ----
    let st = run_custom_task(
        &app,
        &planner,
        "remote_fail",
        json!({"_tool": "remote_fail"}),
    )
    .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Failed);
    assert_eq!(report.error.as_deref(), Some("命令退出码非 0：7"));
    assert!(report.known.iter().any(|k| k.contains("remote-bad")));
    assert!(report.snapshot_id.is_some());

    // ---- timeout kills the remote process group ----
    let started = Instant::now();
    let st = run_custom_task(
        &app,
        &planner,
        "remote_slow",
        json!({"_tool": "remote_slow"}),
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(10));
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Failed);
    assert_eq!(report.error.as_deref(), Some("命令执行超时（1 秒）"));
    assert!(report.snapshot_id.is_some());

    // ---- missing SSH password gives an explicit error without spawning ----
    let _ = std::fs::remove_file(&ssh_log);
    let st = run_custom_task(
        &app,
        &planner,
        "remote_nopass",
        json!({"_tool": "remote_nopass", "target": "x", "name": "y"}),
    )
    .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Failed);
    assert!(report.error.as_deref().unwrap_or("").contains("未配置密码"));
    assert!(
        !ssh_log.exists(),
        "missing password must fail before ssh spawn"
    );

    // ---- local sudo execution via fake sudo on PATH ----
    std::env::set_var("PATH", format!("{}:{}", fake_bin.display(), old_path));
    let st = run_custom_task(
        &app,
        &planner,
        "local_sudo",
        json!({"_tool": "local_sudo", "name": "world"}),
    )
    .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Completed, "{report:?}");
    assert!(report.known.iter().any(|k| k.contains("sudo-local-ok")));
    let sudo_args = std::fs::read_to_string(&sudo_log).expect("fake sudo log");
    assert!(sudo_args.contains("-S"), "{sudo_args}");
    assert!(sudo_args.contains("sh"), "{sudo_args}");
    assert!(sudo_args.contains("-c"), "{sudo_args}");
    assert!(!sudo_args.contains(local_secret));
    let sudo_in = std::fs::read_to_string(&sudo_stdin).unwrap();
    assert_eq!(sudo_in, format!("{local_secret}\n"));
    assert!(scan_dir_for_text(&app.data_dir().join("problems"), local_secret).is_empty());

    // ---- missing local sudo password ----
    let (status, body) = put_json(
        &app,
        "/api/ssh-hosts/local",
        &json!({"clear_sudo_password": true}),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["local_sudo_password_configured"], false);
    let _ = std::fs::remove_file(&sudo_log);
    let st = run_custom_task(
        &app,
        &planner,
        "local_sudo",
        json!({"_tool": "local_sudo", "name": "world"}),
    )
    .await;
    let report = st.reports[0].clone();
    assert_eq!(report.status, ReportStatus::Failed);
    assert!(report
        .error
        .as_deref()
        .unwrap_or("")
        .contains("未配置本机 sudo 密码"));
    assert!(!sudo_log.exists());

    // ---- host delete reference guard ----
    let (status, body) = delete_json(&app, "/api/ssh-hosts/devbox").await;
    assert_eq!(status, 409);
    assert_eq!(err_code(&body), "ssh_host_in_use");
    assert!(err_message(&body).contains("remote_scan"));

    let (status, body) = delete_json(&app, "/api/tools/remote_nopass").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = delete_json(&app, "/api/ssh-hosts/nopass").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["deleted"], "nopass");

    // Host not found / empty update.
    let (status, body) = delete_json(&app, "/api/ssh-hosts/ghost").await;
    assert_eq!(status, 404);
    assert_eq!(err_code(&body), "ssh_host_not_found");
    let (status, body) = put_json(&app, "/api/ssh-hosts/ghost", &json!({"title": "x"})).await;
    assert_eq!(status, 404);
    assert_eq!(err_code(&body), "ssh_host_not_found");

    // ---- restore env ----
    match old_ssh_bin {
        Some(value) => std::env::set_var("BATON_SSH_BIN", value),
        None => std::env::remove_var("BATON_SSH_BIN"),
    }
    std::env::set_var("PATH", old_path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_cli_and_ssh_mcp_require_existing_ssh_host() {
    let app = TestApp::with_scripted(ScriptedPlanner::new(), |_| {}).await;
    let remote_cli = |host: &str| {
        json!({
            "name": "remote_echo",
            "title": "远程回显",
            "description": "远程 CLI 校验测试",
            "scope": "remote",
            "path": "/bin/echo",
            "args_template": "hello {name}",
            "ssh_host": host,
            "enabled": true
        })
    };
    // Missing SSH host is rejected on direct create.
    let (status, body) = app
        .post_json_raw("/api/tools", &remote_cli("missing"))
        .await;
    assert_eq!(status, 400, "body: {body}");
    assert_eq!(err_code(&body), "ssh_host_not_found");

    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "ssh_mcp",
                "title": "SSH MCP",
                "transport": "ssh_stdio",
                "path": "/usr/bin/mcp-server",
                "ssh_host": "missing",
                "enabled": false
            }),
        )
        .await;
    assert_eq!(status, 400, "body: {body}");
    assert_eq!(err_code(&body), "ssh_host_not_found");

    // Creating the SSH host makes both valid.
    let (status, body) = app
        .post_json_raw(
            "/api/ssh-hosts",
            &json!({"id": "devbox", "title": "Devbox", "host": "192.0.2.50", "user": "ctf"}),
        )
        .await;
    assert_eq!(status, 201, "body: {body}");
    let (status, body) = app.post_json_raw("/api/tools", &remote_cli("devbox")).await;
    assert_eq!(status, 201, "body: {body}");
    assert_eq!(body["tool"]["ssh_host"], "devbox");

    // Updating the CLI tool to a dangling host is rejected.
    let (status, body) = put_json(
        &app,
        "/api/tools/remote_echo",
        &json!({"ssh_host": "ghost"}),
    )
    .await;
    assert_eq!(status, 400, "body: {body}");
    assert_eq!(err_code(&body), "ssh_host_not_found");

    let (status, body) = app
        .post_json_raw(
            "/api/mcp-servers",
            &json!({
                "id": "ssh_mcp",
                "title": "SSH MCP",
                "transport": "ssh_stdio",
                "path": "/usr/bin/mcp-server",
                "ssh_host": "devbox",
                "enabled": false
            }),
        )
        .await;
    assert_eq!(status, 201, "body: {body}");
    let (status, body) = put_json(
        &app,
        "/api/mcp-servers/ssh_mcp",
        &json!({"ssh_host": "ghost"}),
    )
    .await;
    assert_eq!(status, 400, "body: {body}");
    assert_eq!(err_code(&body), "ssh_host_not_found");

    // Import reports dangling SSH references per item and does not persist them.
    let (status, body) = app
        .post_json_raw(
            "/api/tools/import",
            &json!({
                "schema": "baton-tools/v1",
                "dry_run": true,
                "cli_tools": [{
                    "name": "bad_import",
                    "title": "坏引用",
                    "description": "不存在的 SSH 主机",
                    "scope": "remote",
                    "path": "/bin/echo",
                    "ssh_host": "nope"
                }],
                "mcp_servers": [{
                    "id": "bad_mcp",
                    "transport": "ssh_stdio",
                    "path": "/usr/bin/mcp-server",
                    "ssh_host": "nope",
                    "enabled": false
                }]
            }),
        )
        .await;
    assert_eq!(status, 200, "body: {body}");
    let cli_errors = body["summary"]["cli_tools"]["errors"].as_array().unwrap();
    assert_eq!(cli_errors.len(), 1);
    assert!(cli_errors[0]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("SSH 主机不存在"));
    assert_eq!(body["summary"]["cli_tools"]["created"], 0);
    let mcp_errors = body["summary"]["mcp_servers"]["errors"].as_array().unwrap();
    assert_eq!(mcp_errors.len(), 1);
    assert!(mcp_errors[0]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("SSH 主机不存在"));
    assert_eq!(body["summary"]["mcp_servers"]["created"], 0);
}
