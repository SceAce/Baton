//! Shell task execution inside an isolated attempt workspace.
//!
//! Safety properties:
//!
//! * The command runs as `sh -c <command>` with `cwd` set to the workspace.
//! * The environment is cleared and rebuilt from safe values only; workflow /
//!   search / dialogue API keys and server configuration are never inherited.
//! * On Unix the shell is started as its own process group; timeout and
//!   cancellation kill the whole group so background children are reaped too.
//! * stdout/stderr are drained concurrently with a bounded buffer; output past
//!   the configured limit is discarded (and marked truncated) without blocking
//!   the child.
//! * `TMPDIR` points to an attempt-scoped directory outside the workspace so
//!   temporary files never pollute snapshots.

use serde_json::Value;
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Maximum accepted command length in characters.
pub(crate) const MAX_COMMAND_CHARS: usize = 8000;
/// Hard upper bound on a shell timeout regardless of configuration.
pub(crate) const MAX_SHELL_TIMEOUT_SECS: u64 = 600;
/// Safe fallback PATH when the parent process has none.
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Per-stream read chunk size.
const READ_CHUNK_BYTES: usize = 16 * 1024;

/// Parsed and validated shell input.
#[derive(Clone, Debug)]
pub(crate) struct ShellInput {
    pub command: String,
    pub timeout_secs: u64,
}

/// Parse `{command, timeout_secs?}` and compute the effective timeout.
///
/// Effective timeout = min(requested or configured, configured, 600), at least
/// one second.
pub(crate) fn parse_shell_input(
    input: &Value,
    configured_timeout_secs: u64,
) -> Result<ShellInput, String> {
    let command = match input.get("command") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => return Err("缺少命令：input.command 必须是非空字符串".into()),
        Some(_) => return Err("input.command 必须是非空字符串".into()),
    };
    if command.trim().is_empty() {
        return Err("命令为空：input.command 不能为空或仅包含空白".into());
    }
    let command_chars = command.chars().count();
    if command_chars > MAX_COMMAND_CHARS {
        return Err(format!(
            "命令过长：最多允许 {MAX_COMMAND_CHARS} 个字符，实际 {command_chars} 个"
        ));
    }

    let requested = match input.get("timeout_secs") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => {
            if let Some(v) = n.as_u64() {
                Some(v)
            } else if let Some(v) = n.as_i64() {
                if v < 0 {
                    return Err("input.timeout_secs 不能为负数".into());
                }
                Some(v as u64)
            } else if let Some(v) = n.as_f64() {
                if !v.is_finite() || v < 0.0 {
                    return Err("input.timeout_secs 不能为负数".into());
                }
                Some(v.floor() as u64)
            } else {
                return Err("input.timeout_secs 必须是非负整数".into());
            }
        }
        Some(_) => return Err("input.timeout_secs 必须是非负整数".into()),
    };

    let base = requested.unwrap_or(configured_timeout_secs);
    // Upper bound is min(configured, 600), but never below one second so that
    // clamp(1, upper) is always valid even for a misconfigured zero timeout.
    let upper = configured_timeout_secs.clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let effective = base.clamp(1, upper);
    Ok(ShellInput {
        command,
        timeout_secs: effective,
    })
}

/// Captured bytes of one output stream (bounded).
#[derive(Clone, Debug, Default)]
pub(crate) struct Captured {
    pub data: Vec<u8>,
    pub total_bytes: u64,
    pub truncated: bool,
}

impl Captured {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }
}

/// How the shell process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellExit {
    /// Exit code 0.
    Success,
    /// Non-zero exit code.
    ExitCode(i32),
    /// Terminated by a signal (Unix).
    Signaled(Option<i32>),
    /// Killed because the effective timeout elapsed.
    Timeout,
    /// Killed because the run was cancelled.
    Cancelled,
    /// The shell process could not be spawned.
    SpawnFailed(String),
    /// Waiting for the process failed unexpectedly.
    IoError(String),
}

/// Full result of one shell invocation.
#[derive(Clone, Debug)]
pub(crate) struct ShellRun {
    pub stdout: Captured,
    pub stderr: Captured,
    pub exit: ShellExit,
    pub timeout_secs: u64,
    pub duration_ms: u64,
}

struct SharedBuf {
    captured: Mutex<Captured>,
}

impl SharedBuf {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            captured: Mutex::new(Captured::default()),
        })
    }

    fn snapshot(&self) -> Captured {
        let guard = self.captured.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    }
}

/// Spawn a task that drains `reader` into a bounded shared buffer. Bytes beyond
/// `cap` are counted and discarded so the child never blocks on a full pipe.
fn spawn_reader<R>(mut reader: R, cap: usize, shared: Arc<SharedBuf>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = vec![0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let mut guard = shared.captured.lock().unwrap_or_else(|e| e.into_inner());
                    guard.total_bytes = guard.total_bytes.saturating_add(n as u64);
                    if guard.data.len() < cap {
                        let room = cap - guard.data.len();
                        let take = room.min(n);
                        guard.data.extend_from_slice(&chunk[..take]);
                    }
                    if guard.total_bytes > cap as u64 {
                        guard.truncated = true;
                    }
                }
                Err(_) => break,
            }
        }
    })
}

#[cfg(unix)]
fn kill_process_tree(child: &mut Child, pid: Option<u32>) {
    if let Some(pid) = pid {
        let pgid = pid as i32;
        // SAFETY: plain libc calls with a pid/pgid we just spawned. The shell is
        // the process-group leader (process_group(0)), so a negative pid kills
        // the shell and every child it spawned in that group.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    // Fallback / belt-and-braces: ask tokio to kill the direct child too.
    let _ = child.start_kill();
}

#[cfg(not(unix))]
fn kill_process_tree(child: &mut Child, _pid: Option<u32>) {
    let _ = child.start_kill();
}

fn classify_exit(status: std::process::ExitStatus) -> ShellExit {
    if let Some(code) = status.code() {
        if code == 0 {
            ShellExit::Success
        } else {
            ShellExit::ExitCode(code)
        }
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ShellExit::Signaled(status.signal())
        }
        #[cfg(not(unix))]
        {
            ShellExit::Signaled(None)
        }
    }
}

/// Run a shell command in `workspace_abs`.
#[allow(dead_code)]
pub(crate) async fn run(
    input: &ShellInput,
    workspace_abs: &std::path::Path,
    tmp_dir: &std::path::Path,
    output_limit_bytes: usize,
    cancel: &CancellationToken,
) -> ShellRun {
    run_with_stdin(
        input,
        workspace_abs,
        tmp_dir,
        output_limit_bytes,
        cancel,
        None,
        &[],
    )
    .await
}

/// Run a shell command with optional stdin data and extra environment entries
/// (e.g. SSH askpass variables). The base environment remains sanitized; extra
/// entries are applied after the safe defaults.
pub(crate) async fn run_with_stdin(
    input: &ShellInput,
    workspace_abs: &std::path::Path,
    tmp_dir: &std::path::Path,
    output_limit_bytes: usize,
    cancel: &CancellationToken,
    stdin_data: Option<Vec<u8>>,
    extra_env: &[(String, String)],
) -> ShellRun {
    let cap = output_limit_bytes.max(1);
    let started = Instant::now();

    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(&input.command);
    cmd.current_dir(workspace_abs);
    // Start from a clean environment: never inherit API keys or server config.
    cmd.env_clear();
    let path: OsString = std::env::var_os("PATH")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from(DEFAULT_PATH));
    cmd.env("PATH", path);
    cmd.env("HOME", workspace_abs);
    cmd.env("TMPDIR", tmp_dir);
    cmd.env("LANG", "C.UTF-8");
    cmd.env("LC_ALL", "C.UTF-8");
    // Preserve an explicitly configured Docker endpoint (non-secret) so
    // containerized analysis tools work when the host uses Colima or another
    // non-default socket. Never inherit arbitrary parent environment.
    if let Some(docker_host) = std::env::var_os("DOCKER_HOST").filter(|value| !value.is_empty()) {
        cmd.env("DOCKER_HOST", docker_host);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    #[cfg(unix)]
    {
        // New process group whose leader is the shell itself.
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return ShellRun {
                stdout: Captured::default(),
                stderr: Captured::default(),
                exit: ShellExit::SpawnFailed(format!("无法启动命令：{err}")),
                timeout_secs: input.timeout_secs,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };
    let pid = child.id();

    if let (Some(data), Some(mut stdin)) = (stdin_data, child.stdin.take()) {
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(&data).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout_shared = SharedBuf::new();
    let stderr_shared = SharedBuf::new();
    let mut stdout_task = child
        .stdout
        .take()
        .map(|pipe| spawn_reader(pipe, cap, stdout_shared.clone()));
    let mut stderr_task = child
        .stderr
        .take()
        .map(|pipe| spawn_reader(pipe, cap, stderr_shared.clone()));

    enum WaitOutcome {
        Exited(std::io::Result<std::process::ExitStatus>),
        Timeout,
        Cancelled,
    }

    let wait_timeout = Duration::from_secs(input.timeout_secs);
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => WaitOutcome::Cancelled,
        _ = tokio::time::sleep(wait_timeout) => WaitOutcome::Timeout,
        result = child.wait() => WaitOutcome::Exited(result),
    };

    let exit = match outcome {
        WaitOutcome::Exited(Ok(status)) => classify_exit(status),
        WaitOutcome::Exited(Err(err)) => ShellExit::IoError(format!("等待命令结束失败：{err}")),
        WaitOutcome::Timeout => {
            kill_process_tree(&mut child, pid);
            // Reap the child so no zombie is left behind.
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            ShellExit::Timeout
        }
        WaitOutcome::Cancelled => {
            kill_process_tree(&mut child, pid);
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            ShellExit::Cancelled
        }
    };

    // Drain remaining pipe output; bound the wait so a process that escaped the
    // group and kept a pipe open cannot hang the worker.
    let drain = async {
        if let Some(handle) = stdout_task.as_mut() {
            let _ = handle.await;
        }
        if let Some(handle) = stderr_task.as_mut() {
            let _ = handle.await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(2), drain)
        .await
        .is_err()
    {
        if let Some(handle) = stdout_task.as_mut() {
            handle.abort();
        }
        if let Some(handle) = stderr_task.as_mut() {
            handle.abort();
        }
        if let Some(handle) = stdout_task.as_mut() {
            let _ = handle.await;
        }
        if let Some(handle) = stderr_task.as_mut() {
            let _ = handle.await;
        }
    }

    ShellRun {
        stdout: stdout_shared.snapshot(),
        stderr: stderr_shared.snapshot(),
        exit,
        timeout_secs: input.timeout_secs,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

/// Build the sanitized shell environment as `(name, value)` pairs for tests.
/// This mirrors [`run`] and never includes configuration secrets.
#[cfg(test)]
pub(crate) fn describe_env(
    workspace_abs: &std::path::Path,
    tmp_dir: &std::path::Path,
) -> Vec<(String, String)> {
    let path = std::env::var("PATH")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_PATH.to_string());
    vec![
        ("PATH".to_string(), path),
        ("HOME".to_string(), workspace_abs.display().to_string()),
        ("TMPDIR".to_string(), tmp_dir.display().to_string()),
        ("LANG".to_string(), "C.UTF-8".to_string()),
        ("LC_ALL".to_string(), "C.UTF-8".to_string()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn input_validation_and_timeout_clamping() {
        let ok = parse_shell_input(&json!({"command": "echo hi", "timeout_secs": 10}), 60).unwrap();
        assert_eq!(ok.command, "echo hi");
        assert_eq!(ok.timeout_secs, 10);

        // Requesting more than configured or the hard cap is clamped.
        let clamped =
            parse_shell_input(&json!({"command": "echo hi", "timeout_secs": 9999}), 60).unwrap();
        assert_eq!(clamped.timeout_secs, 60);
        let capped =
            parse_shell_input(&json!({"command": "echo hi", "timeout_secs": 9999}), 9999).unwrap();
        assert_eq!(capped.timeout_secs, MAX_SHELL_TIMEOUT_SECS);
        // A zero/negative timeout is at least one second.
        let zero =
            parse_shell_input(&json!({"command": "echo hi", "timeout_secs": 0}), 60).unwrap();
        assert_eq!(zero.timeout_secs, 1);
        let default = parse_shell_input(&json!({"command": "echo hi"}), 7).unwrap();
        assert_eq!(default.timeout_secs, 7);
        // A zero configured timeout still yields at least one second.
        let cfg_zero = parse_shell_input(&json!({"command": "echo hi"}), 0).unwrap();
        assert_eq!(cfg_zero.timeout_secs, 1);

        assert!(parse_shell_input(&json!({}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": ""}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": "   "}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": 5}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": "x".repeat(8001)}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": "x".repeat(8000)}), 60).is_ok());
        assert!(parse_shell_input(&json!({"command": "echo", "timeout_secs": -1}), 60).is_err());
        assert!(parse_shell_input(&json!({"command": "echo", "timeout_secs": "5"}), 60).is_err());
    }

    #[test]
    fn env_description_contains_only_safe_values() {
        let env = describe_env(
            std::path::Path::new("/tmp/ws"),
            std::path::Path::new("/tmp/attempt/tmp"),
        );
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, vec!["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"]);
        assert!(env.iter().any(|(k, v)| k == "HOME" && v == "/tmp/ws"));
        assert!(env
            .iter()
            .any(|(k, v)| k == "TMPDIR" && v == "/tmp/attempt/tmp"));
        assert!(!names
            .iter()
            .any(|n| n.contains("KEY") || n.contains("SECRET") || n.starts_with("BATON_")));
    }
}
