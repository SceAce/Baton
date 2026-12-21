//! SSH invocation helpers for remote CLI tools / MCP servers.
//!
//! Passwords and key passphrases are never placed on the command line. When
//! authentication needs a secret we write a tiny temporary askpass script
//! (mode 0700), point `SSH_ASKPASS` at it and pass the secret through an
//! environment variable. The script is removed when its guard drops. Sudo
//! credentials are written to the child's stdin (`sudo -S`).

use super::store::{escape_shell_arg, SshAuth, SshHostConfig, SSH_BIN_ENV};
use std::path::{Path, PathBuf};

/// Guard for a private temporary directory (mode 0700) used for askpass scripts.
#[derive(Debug)]
pub(crate) struct TempDirGuard {
    pub path: PathBuf,
}

impl TempDirGuard {
    pub(crate) fn new(prefix: &str) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("无法创建临时目录 {}：{error}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Temporary askpass script; removed on drop.
#[derive(Debug)]
pub(crate) struct AskpassScript {
    path: PathBuf,
}

impl Drop for AskpassScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl AskpassScript {
    fn write(dir: &Path, secret: &str) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("无法创建 askpass 目录 {}：{error}", dir.display()))?;
        let path = dir.join(format!("baton-askpass-{}.sh", uuid::Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o700);
        }
        let script = "#!/bin/sh\nprintf '%s\\n' \"$BATON_ASKPASS_SECRET\"\n";
        {
            use std::io::Write;
            let mut file = options
                .open(&path)
                .map_err(|error| format!("无法写入 askpass 脚本：{error}"))?;
            file.write_all(script.as_bytes())
                .map_err(|error| format!("无法写入 askpass 脚本：{error}"))?;
            file.sync_all().ok();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("无法设置 askpass 脚本权限：{error}"))?;
        }
        if secret.is_empty() {
            return Err("askpass 密钥为空".to_string());
        }
        Ok(Self { path })
    }
}

/// Fully-resolved SSH child invocation.
#[derive(Debug)]
pub(crate) struct SshRunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Data to feed the SSH process stdin (e.g. sudo password + newline).
    pub stdin: Option<Vec<u8>>,
    /// Sensitive values to redact from logs/errors.
    pub secrets: Vec<String>,
    /// Keeps the temporary askpass script alive until after the child exits.
    pub _askpass: Option<AskpassScript>,
}

/// Resolve the SSH binary: `BATON_SSH_BIN` > `/usr/bin/ssh` (when present) > `ssh`.
pub(crate) fn ssh_binary() -> String {
    if let Ok(raw) = std::env::var(SSH_BIN_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if Path::new("/usr/bin/ssh").is_file() {
        "/usr/bin/ssh".to_string()
    } else {
        "ssh".to_string()
    }
}

fn real_home() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_tilde(path: &str) -> String {
    if path == "~" {
        return real_home()
            .map(|home| home.display().to_string())
            .unwrap_or_else(|| path.to_string());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = real_home() {
            return home.join(rest).display().to_string();
        }
    }
    path.to_string()
}

/// Build a non-interactive SSH invocation for `host`.
///
/// `remote_command` is passed as a single argument (usually
/// `mkdir -p <workdir> && cd <workdir> && <rendered>`).
/// `extra_stdin` is data for the remote command's stdin (for sudo `-S`).
pub(crate) fn build_ssh_command(
    host: &SshHostConfig,
    remote_command: &str,
    askpass_dir: &Path,
    extra_stdin: Option<Vec<u8>>,
) -> Result<SshRunSpec, String> {
    let program = ssh_binary();
    let mut args: Vec<String> = vec![
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        format!("StrictHostKeyChecking={}", host.strict_host_key_checking),
        "-o".to_string(),
        "NumberOfPasswordPrompts=1".to_string(),
        "-p".to_string(),
        host.port.to_string(),
    ];
    let mut env: Vec<(String, String)> = Vec::new();
    let mut secrets: Vec<String> = Vec::new();
    let mut askpass: Option<AskpassScript> = None;

    let secret_for_askpass = match host.auth {
        SshAuth::Password => {
            args.push("-o".to_string());
            args.push("PreferredAuthentications=password".to_string());
            args.push("-o".to_string());
            args.push("PubkeyAuthentication=no".to_string());
            args.push("-o".to_string());
            args.push("PasswordAuthentication=yes".to_string());
            let password = host
                .password
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "SSH 主机未配置密码".to_string())?;
            secrets.push(password.to_string());
            Some(password.to_string())
        }
        SshAuth::Key => {
            let key_path = host
                .private_key_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "SSH 主机未配置私钥路径".to_string())?;
            args.push("-i".to_string());
            args.push(expand_tilde(key_path));
            args.push("-o".to_string());
            args.push("IdentitiesOnly=yes".to_string());
            args.push("-o".to_string());
            args.push("PreferredAuthentications=publickey".to_string());
            if let Some(passphrase) = host.key_passphrase.as_deref().filter(|s| !s.is_empty()) {
                secrets.push(passphrase.to_string());
                Some(passphrase.to_string())
            } else {
                args.push("-o".to_string());
                args.push("BatchMode=yes".to_string());
                None
            }
        }
    };

    if let Some(secret) = secret_for_askpass {
        let script = AskpassScript::write(askpass_dir, &secret)?;
        env.push(("SSH_ASKPASS".to_string(), script.path.display().to_string()));
        env.push(("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()));
        env.push(("DISPLAY".to_string(), "baton:0".to_string()));
        env.push(("BATON_ASKPASS_SECRET".to_string(), secret));
        askpass = Some(script);
    }

    if let Some(password) = host.sudo_password.as_deref().filter(|s| !s.is_empty()) {
        if !secrets.iter().any(|existing| existing == password) {
            secrets.push(password.to_string());
        }
    }
    if let Some(home) = real_home() {
        env.push(("HOME".to_string(), home.display().to_string()));
    }

    args.push(format!("{}@{}", host.user, host.host));
    args.push(remote_command.to_string());

    Ok(SshRunSpec {
        program,
        args,
        env,
        stdin: extra_stdin,
        secrets,
        _askpass: askpass,
    })
}

/// Render an invocation as a single shell command line for `sh -c` (used by
/// the existing process-group runner). No secret is included.
pub(crate) fn shell_command_line(spec: &SshRunSpec) -> String {
    let mut parts = vec![escape_shell_arg(&spec.program)];
    for arg in &spec.args {
        parts.push(escape_shell_arg(arg));
    }
    parts.join(" ")
}

pub(crate) fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

/// Configure a `tokio::process::Command` for SSH (used by ssh_stdio MCP).
pub(crate) fn configure_ssh_child(spec: &SshRunSpec) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&spec.args);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    // Inherit the rest of the environment for ssh config/known_hosts lookup;
    // the caller controls piped stdin/stdout/stderr.
    cmd.kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

/// Build a remote directory + command wrapper: `mkdir -p <workdir> && cd <workdir> && <command>`.
pub(crate) fn remote_wrapped_command(workdir: &str, command: &str) -> String {
    let quoted = escape_shell_arg(workdir);
    format!("mkdir -p {quoted} && cd {quoted} && {command}")
}

/// Wrap a rendered command for sudo over stdin: `sudo -S -p '' sh -c '<cmd>'`.
pub(crate) fn sudo_command(rendered: &str) -> String {
    format!("sudo -S -p '' sh -c {}", escape_shell_arg(rendered))
}

/// Resolve the sudo password for a remote host: explicit `sudo_password` first,
/// then login `password`.
pub(crate) fn remote_sudo_password(host: &SshHostConfig) -> Option<String> {
    host.sudo_password
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| host.password.clone().filter(|s| !s.is_empty()))
}

pub(crate) fn kill_process_group(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let pgid = pid as i32;
        // SAFETY: plain libc calls with a pid we just spawned as a group leader.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}
