//! Minimal MCP (Model Context Protocol) client supporting:
//! - local `stdio` servers (JSON-RPC 2.0 over stdin/stdout, line-delimited and
//!   Content-Length framing);
//! - `http` / `sse` servers via POST JSON-RPC (JSON and SSE responses,
//!   `Mcp-Session-Id` propagation);
//! - `ssh_stdio` servers via the system OpenSSH client.
//!
//! Every operation is bounded by a timeout and optionally a cancellation token;
//! the child process group is killed on timeout/cancel/drop. Secrets from env,
//! headers and SSH credentials are redacted from all error strings.

use super::ssh::{
    build_ssh_command, configure_ssh_child, kill_process_group, redact_secrets,
    remote_wrapped_command, AskpassScript, TempDirGuard,
};
use super::store::{
    escape_shell_arg, McpServerConfig, McpTransport, SshHostsConfig, SSH_CONNECT_TIMEOUT_SECS,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::io;
use std::process::Stdio as StdioConfig;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

const STDERR_CAPTURE_BYTES: usize = 8192;
const MAX_MCP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOOL_PAGES: usize = 50;

/// Minimal inherited environment for local stdio MCP servers. Everything else
/// (including Baton's own `BATON_*` secrets/config pointers) is removed before
/// applying the server's configured env map.
const SAFE_STDIO_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "SystemRoot",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
];

fn apply_safe_stdio_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in SAFE_STDIO_ENV_KEYS {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

/// Read one newline-terminated line without allowing an untrusted server to
/// allocate unbounded memory. Returns `None` on clean EOF with no bytes.
async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if out.is_empty() { None } else { Some(out) });
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            let take = pos + 1;
            if out.len().saturating_add(take) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP 消息超过大小上限",
                ));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(Some(out));
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "MCP 消息超过大小上限",
            ));
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpToolInfo {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, Default)]
pub struct McpCallResult {
    pub texts: Vec<String>,
    pub is_error: bool,
    pub raw_content: Value,
}

#[derive(Clone, Debug)]
pub enum McpError {
    Cancelled,
    Timeout(u64),
    Protocol(String),
    Transport(String),
}

impl McpError {
    pub fn message(&self) -> String {
        match self {
            Self::Cancelled => "MCP 调用已取消".to_string(),
            Self::Timeout(secs) => format!("MCP 操作超时（{secs} 秒）"),
            Self::Protocol(message) | Self::Transport(message) => message.clone(),
        }
    }

    fn redact(self, secrets: &[String]) -> Self {
        match self {
            Self::Cancelled => Self::Cancelled,
            Self::Timeout(secs) => Self::Timeout(secs),
            Self::Protocol(message) => Self::Protocol(redact_secrets(&message, secrets)),
            Self::Transport(message) => Self::Transport(redact_secrets(&message, secrets)),
        }
    }
}

impl std::fmt::Display for McpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

fn collect_secrets(cfg: &McpServerConfig, hosts: &SshHostsConfig) -> Vec<String> {
    let mut secrets: Vec<String> = Vec::new();
    for value in cfg.env.values().chain(cfg.headers.values()) {
        if !value.is_empty() && !secrets.contains(value) {
            secrets.push(value.clone());
        }
    }
    if let Some(host_id) = &cfg.ssh_host {
        if let Some(host) = hosts.hosts.get(host_id) {
            for value in [
                host.password.as_deref(),
                host.key_passphrase.as_deref(),
                host.sudo_password.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                if !value.is_empty() && !secrets.contains(&value.to_string()) {
                    secrets.push(value.to_string());
                }
            }
        }
    }
    secrets.sort_by_key(|value| std::cmp::Reverse(value.len()));
    secrets
}

/// Discover tools exposed by an MCP server.
pub async fn discover_tools(
    cfg: &McpServerConfig,
    hosts: &SshHostsConfig,
    timeout: Duration,
) -> Result<Vec<McpToolInfo>, McpError> {
    let secrets = collect_secrets(cfg, hosts);
    let flow = async move {
        let mut client = open_client(cfg, hosts, timeout).await?;
        initialize(&mut client).await?;
        list_tools(&mut client).await
    };
    let result = run_with_limit(timeout, flow, None).await;
    result.map_err(|error| error.redact(&secrets))
}

/// Invoke one MCP tool.
pub async fn call_tool(
    cfg: &McpServerConfig,
    hosts: &SshHostsConfig,
    tool_name: &str,
    arguments: Value,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<McpCallResult, McpError> {
    let secrets = collect_secrets(cfg, hosts);
    let tool_name_owned = tool_name.to_string();
    let flow = async move {
        let mut client = open_client(cfg, hosts, timeout).await?;
        initialize(&mut client).await?;
        let result = client
            .request(
                "tools/call",
                json!({ "name": tool_name_owned, "arguments": arguments }),
            )
            .await?;
        parse_call_result(result)
    };
    let result = run_with_limit(timeout, flow, Some(cancel)).await;
    match result {
        Ok(mut call) => {
            call.texts = call
                .texts
                .into_iter()
                .map(|text| redact_secrets(&text, &secrets))
                .collect();
            Ok(call)
        }
        Err(error) => Err(error.redact(&secrets)),
    }
}

fn parse_call_result(result: Value) -> Result<McpCallResult, McpError> {
    let Some(obj) = result.as_object() else {
        return Err(McpError::Protocol(
            "MCP tools/call 响应不是对象".to_string(),
        ));
    };
    let is_error = obj.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let content = obj.get("content").cloned().unwrap_or(Value::Null);
    let mut texts = Vec::new();
    if let Some(items) = content.as_array() {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    texts.push(text.to_string());
                }
            } else if item.is_string() {
                texts.push(item.as_str().unwrap_or_default().to_string());
            }
        }
    } else if let Some(text) = content.as_str() {
        texts.push(text.to_string());
    }
    Ok(McpCallResult {
        texts,
        is_error,
        raw_content: content,
    })
}

async fn run_with_limit<F, T>(
    timeout: Duration,
    flow: F,
    cancel: Option<&CancellationToken>,
) -> Result<T, McpError>
where
    F: std::future::Future<Output = Result<T, McpError>>,
{
    let timeout = timeout.max(Duration::from_secs(1));
    match cancel {
        Some(token) => {
            tokio::select! {
                biased;
                _ = token.cancelled() => Err(McpError::Cancelled),
                result = tokio::time::timeout(timeout, flow) => match result {
                    Ok(value) => value,
                    Err(_) => Err(McpError::Timeout(timeout.as_secs())),
                }
            }
        }
        None => match tokio::time::timeout(timeout, flow).await {
            Ok(value) => value,
            Err(_) => Err(McpError::Timeout(timeout.as_secs())),
        },
    }
}

enum Client {
    Stdio(Box<StdioClient>),
    Http(HttpClient),
}

impl Client {
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        match self {
            Self::Stdio(client) => client.request(method, params).await,
            Self::Http(client) => client.request(method, params).await,
        }
    }

    async fn notify(&mut self, method: &str) -> Result<(), McpError> {
        match self {
            Self::Stdio(client) => client.notify(method).await,
            Self::Http(client) => client.notify(method).await,
        }
    }
}

async fn initialize(client: &mut Client) -> Result<(), McpError> {
    let params = json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "clientInfo": { "name": "baton", "version": "0.1" }
    });
    let _ = client.request("initialize", params).await?;
    client.notify("notifications/initialized").await?;
    Ok(())
}

async fn list_tools(client: &mut Client) -> Result<Vec<McpToolInfo>, McpError> {
    let mut tools_out = Vec::new();
    let mut cursor: Option<String> = None;
    for _page in 0..MAX_TOOL_PAGES {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let result = client.request("tools/list", params).await?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for tool in tools {
            let Some(name) = tool
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let title = tool
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    tool.get("annotations")
                        .and_then(|a| a.get("title"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let input_schema = tool
                .get("inputSchema")
                .or_else(|| tool.get("input_schema"))
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            tools_out.push(McpToolInfo {
                name: name.to_string(),
                title,
                description,
                input_schema,
            });
        }
        let next = result
            .get("nextCursor")
            .or_else(|| result.get("next_cursor"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_string);
        match next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(tools_out)
}

async fn open_client(
    cfg: &McpServerConfig,
    hosts: &SshHostsConfig,
    _timeout: Duration,
) -> Result<Client, McpError> {
    let secrets = collect_secrets(cfg, hosts);
    match cfg.transport {
        McpTransport::Stdio => {
            let path = cfg
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| McpError::Transport("MCP stdio server 缺少 path".to_string()))?;
            let mut cmd = Command::new(path);
            apply_safe_stdio_env(&mut cmd);
            cmd.args(&cfg.args);
            if let Some(cwd) = cfg.cwd.as_deref() {
                cmd.current_dir(cwd);
            }
            for (key, value) in &cfg.env {
                cmd.env(key, value);
            }
            cmd.stdin(StdioConfig::piped());
            cmd.stdout(StdioConfig::piped());
            cmd.stderr(StdioConfig::piped());
            cmd.kill_on_drop(true);
            #[cfg(unix)]
            {
                cmd.process_group(0);
            }
            let child = cmd.spawn().map_err(|error| {
                McpError::Transport(format!("无法启动 MCP server（{path}）：{error}"))
            })?;
            let client = StdioClient::from_owned_child(child, None, None, secrets);
            Ok(Client::Stdio(Box::new(client)))
        }
        McpTransport::SshStdio => {
            let path = cfg
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| {
                    McpError::Transport("ssh_stdio MCP server 缺少远程 path".to_string())
                })?;
            let host_id = cfg
                .ssh_host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .ok_or_else(|| {
                    McpError::Transport("ssh_stdio MCP server 缺少 ssh_host".to_string())
                })?;
            let host = hosts
                .hosts
                .get(host_id)
                .ok_or_else(|| McpError::Transport(format!("SSH 主机不存在：{host_id}")))?;
            if !host.enabled {
                return Err(McpError::Transport(format!("SSH 主机已禁用：{host_id}")));
            }
            let mut exec = format!("exec {}", escape_shell_arg(path));
            for arg in &cfg.args {
                exec.push(' ');
                exec.push_str(&escape_shell_arg(arg));
            }
            let workdir = cfg
                .cwd
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&host.workdir);
            let remote = remote_wrapped_command(workdir, &exec);
            let temp = TempDirGuard::new("baton-mcp-ssh").map_err(McpError::Transport)?;
            let spec =
                build_ssh_command(host, &remote, &temp.path, None).map_err(McpError::Transport)?;
            let mut cmd = configure_ssh_child(&spec);
            cmd.stdin(StdioConfig::piped());
            cmd.stdout(StdioConfig::piped());
            cmd.stderr(StdioConfig::piped());
            let child = cmd
                .spawn()
                .map_err(|error| McpError::Transport(format!("无法启动 SSH MCP 连接：{error}")))?;
            let askpass = spec._askpass;
            let client = StdioClient::from_owned_child(child, Some(temp), askpass, secrets);
            Ok(Client::Stdio(Box::new(client)))
        }
        McpTransport::Http | McpTransport::Sse => {
            let url = cfg
                .url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .ok_or_else(|| McpError::Transport("MCP HTTP server 缺少 url".to_string()))?;
            let mut headers = reqwest::header::HeaderMap::new();
            for (key, value) in &cfg.headers {
                let name = reqwest::header::HeaderName::from_bytes(key.trim().as_bytes())
                    .map_err(|_| McpError::Transport(format!("MCP header 名称非法：{key}")))?;
                let val = reqwest::header::HeaderValue::from_str(value)
                    .map_err(|_| McpError::Transport(format!("MCP header 值非法：{key}")))?;
                headers.insert(name, val);
            }
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(cfg.timeout_secs.clamp(1, 120).max(1)))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| McpError::Transport(format!("无法创建 HTTP 客户端：{error}")))?;
            Ok(Client::Http(HttpClient {
                client,
                url: url.to_string(),
                headers,
                session_id: None,
                next_id: 1,
                secrets,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// stdio transport
// ---------------------------------------------------------------------------

struct StdioClient {
    child: Option<Child>,
    pid: Option<u32>,
    stdin: Option<ChildStdin>,
    reader: Option<BufReader<ChildStdout>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    next_id: u64,
    secrets: Vec<String>,
    _temp: Option<TempDirGuard>,
    _askpass: Option<AskpassScript>,
}

impl StdioClient {
    fn from_owned_child(
        mut child: Child,
        temp: Option<TempDirGuard>,
        askpass: Option<AskpassScript>,
        secrets: Vec<String>,
    ) -> Self {
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(stderr_pipe) = stderr_pipe {
            spawn_stderr_reader(stderr_pipe, stderr.clone());
        }
        Self {
            child: Some(child),
            pid,
            stdin,
            reader: stdout.map(BufReader::new),
            stderr,
            next_id: 1,
            secrets,
            _temp: temp,
            _askpass: askpass,
        }
    }

    fn stderr_tail(&self) -> String {
        let guard = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        redact_secrets(String::from_utf8_lossy(&guard).trim(), &self.secrets)
    }

    async fn send_value(&mut self, value: &Value) -> Result<(), McpError> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(McpError::Transport("MCP server stdin 不可用".to_string()));
        };
        let mut bytes = serde_json::to_vec(value)
            .map_err(|error| McpError::Protocol(format!("序列化 MCP 消息失败：{error}")))?;
        bytes.push(b'\n');
        stdin
            .write_all(&bytes)
            .await
            .map_err(|error| McpError::Transport(format!("写入 MCP server 失败：{error}")))?;
        stdin
            .flush()
            .await
            .map_err(|error| McpError::Transport(format!("刷新 MCP server 输入失败：{error}")))?;
        Ok(())
    }

    async fn notify(&mut self, method: &str) -> Result<(), McpError> {
        self.send_value(&json!({ "jsonrpc": "2.0", "method": method }))
            .await
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_value(&payload).await?;
        loop {
            let message = match self.read_message().await {
                Ok(Some(message)) => message,
                Ok(None) => {
                    let tail = self.stderr_tail();
                    let suffix = if tail.is_empty() {
                        String::new()
                    } else {
                        format!("；stderr：{}", truncate_text(&tail, 400))
                    };
                    return Err(McpError::Transport(format!(
                        "MCP server 在执行 {method} 时关闭了连接{suffix}"
                    )));
                }
                Err(error) => {
                    let tail = self.stderr_tail();
                    let suffix = if tail.is_empty() {
                        String::new()
                    } else {
                        format!("；stderr：{}", truncate_text(&tail, 400))
                    };
                    return Err(McpError::Transport(format!(
                        "读取 MCP server 响应失败：{error}{suffix}"
                    )));
                }
            };
            if !response_matches(&message, id) {
                // Server notifications or requests are ignored while waiting
                // for our response id.
                continue;
            }
            return extract_rpc_result(&message, method);
        }
    }

    async fn read_message(&mut self) -> io::Result<Option<Value>> {
        let Some(reader) = self.reader.as_mut() else {
            return Ok(None);
        };
        read_json_message(reader).await
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        self.reader.take();
        self.stdin.take();
        if let Some(mut child) = self.child.take() {
            kill_process_group(&mut child, self.pid);
            // Reap asynchronously when a runtime is available so timed-out or
            // cancelled servers do not linger as zombies.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                });
            }
        }
    }
}

fn spawn_stderr_reader(mut stderr: ChildStderr, target: Arc<Mutex<Vec<u8>>>) {
    tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut guard = target.lock().unwrap_or_else(|e| e.into_inner());
                    guard.extend_from_slice(&chunk[..n]);
                    if guard.len() > STDERR_CAPTURE_BYTES {
                        let excess = guard.len() - STDERR_CAPTURE_BYTES;
                        guard.drain(..excess);
                    }
                }
            }
        }
    });
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn parse_content_length(line: &str) -> Option<usize> {
    let lower = line.trim().to_ascii_lowercase();
    let rest = lower.strip_prefix("content-length:")?.trim();
    rest.parse::<usize>().ok()
}

async fn read_json_message(reader: &mut BufReader<ChildStdout>) -> io::Result<Option<Value>> {
    loop {
        let Some(line) = read_line_bounded(reader, MAX_MCP_BODY_BYTES).await? else {
            return Ok(None);
        };
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(len) = parse_content_length(trimmed) {
            if len > MAX_MCP_BODY_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "MCP 消息超过大小上限",
                ));
            }
            // Consume remaining headers until a blank line.
            loop {
                let Some(header) = read_line_bounded(reader, MAX_MCP_BODY_BYTES).await? else {
                    return Ok(None);
                };
                if String::from_utf8_lossy(&header).trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            reader.read_exact(&mut body).await?;
            let value: Value = serde_json::from_slice(&body)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            return Ok(Some(value));
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                return Ok(Some(value));
            }
        }
        // Ignore unrelated log lines emitted on stdout.
    }
}

fn response_matches(message: &Value, id: u64) -> bool {
    match message.get("id") {
        Some(Value::Number(number)) => {
            number.as_u64() == Some(id) || number.as_i64() == Some(id as i64)
        }
        Some(Value::String(text)) => text == &id.to_string(),
        _ => false,
    }
}

fn extract_rpc_result(message: &Value, method: &str) -> Result<Value, McpError> {
    if let Some(error) = message.get("error") {
        let detail = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Err(McpError::Protocol(format!(
            "MCP {method} 返回错误：{detail}"
        )));
    }
    Ok(message.get("result").cloned().unwrap_or(Value::Null))
}

// ---------------------------------------------------------------------------
// HTTP / SSE transport
// ---------------------------------------------------------------------------

/// Read a bounded HTTP response body; oversized responses fail instead of
/// buffering an untrusted server's entire output in memory.
async fn read_response_bytes_limited(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, McpError> {
    let mut stream = response.bytes_stream();
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| McpError::Transport(format!("读取 MCP HTTP 响应失败：{error}")))?;
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(McpError::Transport("MCP HTTP 响应超过大小上限".to_string()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

struct HttpClient {
    client: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    session_id: Option<String>,
    next_id: u64,
    secrets: Vec<String>,
}

impl HttpClient {
    fn build_headers(&self) -> Result<reqwest::header::HeaderMap, McpError> {
        let mut headers = self.headers.clone();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(session) = &self.session_id {
            let value = reqwest::header::HeaderValue::from_str(session)
                .map_err(|_| McpError::Transport("MCP session id 非法".to_string()))?;
            headers.insert("mcp-session-id", value);
        }
        Ok(headers)
    }

    async fn notify(&mut self, method: &str) -> Result<(), McpError> {
        let payload = json!({ "jsonrpc": "2.0", "method": method });
        let headers = self.build_headers()?;
        let response = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|error| McpError::Transport(format!("MCP HTTP 请求失败：{error}")))?;
        self.capture_session(&response);
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let bytes = read_response_bytes_limited(response, MAX_MCP_BODY_BYTES).await?;
            let text = String::from_utf8_lossy(&bytes);
            let text = redact_secrets(text.trim(), &self.secrets);
            return Err(McpError::Transport(format!(
                "MCP HTTP 通知失败（HTTP {status}）：{}",
                truncate_text(&text, 300)
            )));
        }
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let headers = self.build_headers()?;
        let response = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|error| McpError::Transport(format!("MCP HTTP 请求失败：{error}")))?;
        self.capture_session(&response);
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let bytes = read_response_bytes_limited(response, MAX_MCP_BODY_BYTES).await?;
            let text = String::from_utf8_lossy(&bytes);
            let text = redact_secrets(text.trim(), &self.secrets);
            return Err(McpError::Transport(format!(
                "MCP HTTP 请求失败（HTTP {status}）：{}",
                truncate_text(&text, 300)
            )));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.contains("text/event-stream") {
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            let mut received = 0usize;
            loop {
                match stream.next().await {
                    Some(Ok(bytes)) => {
                        received += bytes.len();
                        if received > MAX_MCP_BODY_BYTES {
                            return Err(McpError::Transport(
                                "MCP HTTP SSE 响应超过大小上限".to_string(),
                            ));
                        }
                        buffer.push_str(&String::from_utf8_lossy(&bytes));
                        if buffer.contains("\r\n") {
                            buffer = buffer.replace("\r\n", "\n");
                        }
                        while let Some(frame) = take_sse_event(&mut buffer) {
                            if let Some(message) = parse_sse_json(&frame) {
                                if response_matches(&message, id) {
                                    return extract_rpc_result(&message, method);
                                }
                            }
                        }
                    }
                    Some(Err(error)) => {
                        return Err(McpError::Transport(format!(
                            "读取 MCP SSE 响应失败：{error}"
                        )))
                    }
                    None => break,
                }
            }
            if !buffer.trim().is_empty() {
                for line in buffer.lines() {
                    if let Some(data) = line.strip_prefix("data:") {
                        let data = data.trim_start();
                        if let Ok(message) = serde_json::from_str::<Value>(data) {
                            if response_matches(&message, id) {
                                return extract_rpc_result(&message, method);
                            }
                        }
                    }
                }
            }
            return Err(McpError::Transport(format!(
                "MCP SSE 响应未包含 {method} 的结果"
            )));
        }
        let bytes = read_response_bytes_limited(response, MAX_MCP_BODY_BYTES).await?;
        let text = String::from_utf8_lossy(&bytes);
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            McpError::Transport(format!(
                "MCP HTTP 响应不是合法 JSON：{error}；内容：{}",
                truncate_text(text.trim(), 200)
            ))
        })?;
        if let Some(items) = value.as_array() {
            for item in items {
                if response_matches(item, id) {
                    return extract_rpc_result(item, method);
                }
            }
            return Err(McpError::Protocol(format!(
                "MCP {method} 响应未包含请求 id"
            )));
        }
        extract_rpc_result(&value, method)
    }

    fn capture_session(&mut self, response: &reqwest::Response) {
        if let Some(value) = response.headers().get("mcp-session-id") {
            if let Ok(text) = value.to_str() {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    self.session_id = Some(trimmed.to_string());
                }
            }
        }
    }
}

fn take_sse_event(buffer: &mut String) -> Option<String> {
    let pos = buffer.find("\n\n")?;
    let frame = buffer[..pos].to_string();
    buffer.drain(..pos + 2);
    Some(frame)
}

fn parse_sse_json(frame: &str) -> Option<Value> {
    let mut data_lines = Vec::new();
    for line in frame.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let joined = data_lines.join("\n");
    serde_json::from_str::<Value>(&joined).ok()
}

/// Default timeouts for quick operations (kept for callers/tests).
pub fn default_connect_timeout() -> Duration {
    Duration::from_secs(SSH_CONNECT_TIMEOUT_SECS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_line_bounded_limits_line_length_without_unbounded_growth() {
        let data: &[u8] = b"hello\nworld\n";
        let mut reader = BufReader::new(data);
        assert_eq!(
            read_line_bounded(&mut reader, 16).await.expect("line 1"),
            Some(b"hello\n".to_vec())
        );
        assert_eq!(
            read_line_bounded(&mut reader, 16).await.expect("line 2"),
            Some(b"world\n".to_vec())
        );
        assert_eq!(read_line_bounded(&mut reader, 16).await.expect("eof"), None);

        let oversized = vec![b'a'; 64];
        let mut reader = BufReader::new(oversized.as_slice());
        let error = read_line_bounded(&mut reader, 16)
            .await
            .expect_err("oversized line must fail");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let mut reader = BufReader::new(&b"abc"[..]);
        assert_eq!(
            read_line_bounded(&mut reader, 16)
                .await
                .expect("unterminated eof"),
            Some(b"abc".to_vec())
        );
    }
}
