//! Persistent configuration for the professional security-tools layer.
//!
//! Three files are kept separate from the main `config.toml`:
//! - `tools.toml` — built-in disable list, CLI tools and MCP servers;
//! - `ssh_hosts.toml` — SSH hosts and the local sudo credential.
//!
//! Both files contain write-only secrets and are always written atomically
//! with mode `0600`. Paths are derived from `AppConfig::config_file_path()`'s
//! parent directory unless overridden by `BATON_TOOLS_CONFIG` /
//! `BATON_SSH_HOSTS_CONFIG`.

use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const TOOLS_CONFIG_ENV: &str = "BATON_TOOLS_CONFIG";
pub const SSH_HOSTS_CONFIG_ENV: &str = "BATON_SSH_HOSTS_CONFIG";
pub const SSH_BIN_ENV: &str = "BATON_SSH_BIN";

pub const TOOL_ID_MAX_LEN: usize = 48;
pub const CLI_PATH_MAX_CHARS: usize = 1024;
pub const CLI_ARGS_MAX_CHARS: usize = 4000;
pub const CLI_PROMPT_USAGE_MAX_CHARS: usize = 4000;
pub const CLI_DESCRIPTION_MAX_CHARS: usize = 1000;
pub const CLI_TITLE_MAX_CHARS: usize = 100;
pub const CLI_TIMEOUT_DEFAULT_SECS: u64 = 60;
pub const CLI_TIMEOUT_MIN_SECS: u64 = 1;
pub const CLI_TIMEOUT_MAX_SECS: u64 = 600;
pub const MCP_TIMEOUT_DEFAULT_SECS: u64 = 15;
pub const MCP_TIMEOUT_MIN_SECS: u64 = 1;
pub const MCP_TIMEOUT_MAX_SECS: u64 = 120;
pub const MCP_SERVER_TITLE_MAX_CHARS: usize = 100;
pub const MCP_SERVER_DESCRIPTION_MAX_CHARS: usize = 1000;
pub const SSH_DEFAULT_PORT: u16 = 22;
pub const SSH_DEFAULT_WORKDIR: &str = "/tmp/baton-work";
pub const SSH_CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolScope {
    #[default]
    Local,
    Remote,
}

impl ToolScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransport {
    #[default]
    Stdio,
    Http,
    Sse,
    SshStdio,
}

impl McpTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::SshStdio => "ssh_stdio",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stdio" => Some(Self::Stdio),
            "http" => Some(Self::Http),
            "sse" => Some(Self::Sse),
            "ssh_stdio" => Some(Self::SshStdio),
            _ => None,
        }
    }

    pub fn is_remote(self) -> bool {
        !matches!(self, Self::Stdio)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshAuth {
    #[default]
    Password,
    Key,
}

impl SshAuth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Key => "key",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "password" => Some(Self::Password),
            "key" => Some(Self::Key),
            _ => None,
        }
    }
}

/// One CLI tool definition stored under `[cli_tools.<name>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CliToolConfig {
    pub title: String,
    pub description: String,
    pub scope: ToolScope,
    pub path: String,
    pub args_template: String,
    pub prompt_usage: Option<String>,
    pub timeout_secs: u64,
    pub requires_materials: bool,
    pub use_sudo: bool,
    pub ssh_host: Option<String>,
    pub enabled: bool,
    pub tags: Vec<String>,
}

impl Default for CliToolConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            scope: ToolScope::Local,
            path: String::new(),
            args_template: String::new(),
            prompt_usage: None,
            timeout_secs: CLI_TIMEOUT_DEFAULT_SECS,
            requires_materials: true,
            use_sudo: false,
            ssh_host: None,
            enabled: true,
            tags: Vec::new(),
        }
    }
}

/// One MCP server definition stored under `[mcp_servers.<id>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    pub title: String,
    pub description: String,
    pub transport: McpTransport,
    pub enabled: bool,
    pub path: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub ssh_host: Option<String>,
    pub timeout_secs: u64,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            transport: McpTransport::Stdio,
            enabled: true,
            path: None,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
            ssh_host: None,
            timeout_secs: MCP_TIMEOUT_DEFAULT_SECS,
        }
    }
}

/// One SSH host definition stored under `[hosts.<id>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshHostConfig {
    pub title: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub private_key_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_passphrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sudo_password: Option<String>,
    pub workdir: String,
    pub strict_host_key_checking: String,
    pub enabled: bool,
}

impl Default for SshHostConfig {
    fn default() -> Self {
        Self {
            title: String::new(),
            host: String::new(),
            port: SSH_DEFAULT_PORT,
            user: String::new(),
            auth: SshAuth::Password,
            password: None,
            private_key_path: None,
            key_passphrase: None,
            sudo_password: None,
            workdir: SSH_DEFAULT_WORKDIR.to_string(),
            strict_host_key_checking: "accept-new".to_string(),
            enabled: true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSudoConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sudo_password: Option<String>,
}

/// Contents of `tools.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolLayerConfig {
    pub settings: ToolSettings,
    pub cli_tools: BTreeMap<String, CliToolConfig>,
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolSettings {
    pub disabled_builtins: Vec<String>,
    pub disabled_mcp_tools: Vec<String>,
}

/// Contents of `ssh_hosts.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SshHostsConfig {
    pub local: LocalSudoConfig,
    pub hosts: BTreeMap<String, SshHostConfig>,
}

fn env_path_override(name: &str) -> Option<PathBuf> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .map(absolutize)
}

fn absolutize(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    }
}

fn config_dir(config: &AppConfig) -> PathBuf {
    config
        .config_file_path()
        .parent()
        .map(Path::to_path_buf)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Path of `tools.toml` derived from the effective main config path or
/// `BATON_TOOLS_CONFIG`.
pub fn tools_config_path(config: &AppConfig) -> PathBuf {
    env_path_override(TOOLS_CONFIG_ENV).unwrap_or_else(|| config_dir(config).join("tools.toml"))
}

/// Path of `ssh_hosts.toml` derived from the effective main config path or
/// `BATON_SSH_HOSTS_CONFIG`.
pub fn ssh_hosts_config_path(config: &AppConfig) -> PathBuf {
    env_path_override(SSH_HOSTS_CONFIG_ENV)
        .unwrap_or_else(|| config_dir(config).join("ssh_hosts.toml"))
}

/// POSIX shell single-quote escaping: `'` becomes `'\''`.
pub fn escape_shell_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Valid tool / host / server ID: `^[a-z][a-z0-9_-]{0,47}$`.
pub fn is_valid_tool_id(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    name.len() <= TOOL_ID_MAX_LEN
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
}

pub fn validate_tool_id(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("工具名称不能为空".to_string());
    }
    if !is_valid_tool_id(name) {
        return Err(
            "工具名称非法：必须匹配 ^[a-z][a-z0-9_-]{0,47}$（小写字母开头，可含数字、下划线、连字符，最多 48 字符）"
                .to_string(),
        );
    }
    Ok(())
}

pub fn validate_cli_tool_name(name: &str) -> Result<(), String> {
    validate_tool_id(name)?;
    if crate::tools::is_builtin_tool_name(name) {
        return Err(format!("工具名称不能与内置工具重名：{name}"));
    }
    if name.starts_with("mcp__") {
        return Err("CLI 工具名称不能使用保留前缀 mcp__".to_string());
    }
    Ok(())
}

pub fn validate_cli_config(name: &str, cfg: &CliToolConfig) -> Result<(), String> {
    validate_cli_tool_name(name)?;
    let title = cfg.title.trim();
    if title.is_empty() {
        return Err("工具标题不能为空".to_string());
    }
    if title.chars().count() > CLI_TITLE_MAX_CHARS {
        return Err(format!("工具标题过长：最多 {CLI_TITLE_MAX_CHARS} 个字符"));
    }
    let description = cfg.description.trim();
    if description.is_empty() {
        return Err("工具描述不能为空".to_string());
    }
    if description.chars().count() > CLI_DESCRIPTION_MAX_CHARS {
        return Err(format!(
            "工具描述过长：最多 {CLI_DESCRIPTION_MAX_CHARS} 个字符"
        ));
    }
    let path = cfg.path.trim();
    if path.is_empty() {
        return Err("工具路径不能为空".to_string());
    }
    if path.chars().count() > CLI_PATH_MAX_CHARS {
        return Err(format!("工具路径过长：最多 {CLI_PATH_MAX_CHARS} 个字符"));
    }
    if path
        .chars()
        .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
    {
        return Err("工具路径不能包含控制字符".to_string());
    }
    if cfg.args_template.chars().count() > CLI_ARGS_MAX_CHARS {
        return Err(format!("参数模板过长：最多 {CLI_ARGS_MAX_CHARS} 个字符"));
    }
    crate::tools::parse_command_template(&cfg.args_template)?;
    if let Some(usage) = &cfg.prompt_usage {
        if usage.trim().chars().count() > CLI_PROMPT_USAGE_MAX_CHARS {
            return Err(format!(
                "prompt_usage 过长：最多 {CLI_PROMPT_USAGE_MAX_CHARS} 个字符"
            ));
        }
    }
    if !(CLI_TIMEOUT_MIN_SECS..=CLI_TIMEOUT_MAX_SECS).contains(&cfg.timeout_secs) {
        return Err(format!(
            "timeout_secs 必须在 {CLI_TIMEOUT_MIN_SECS} 到 {CLI_TIMEOUT_MAX_SECS} 之间"
        ));
    }
    if cfg.tags.len() > 20 {
        return Err("tags 最多允许 20 个".to_string());
    }
    for tag in &cfg.tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Err("tags 不能包含空字符串".to_string());
        }
        if trimmed.chars().count() > 50 {
            return Err(format!("tag 过长：{trimmed}"));
        }
    }
    match cfg.scope {
        ToolScope::Remote => match cfg.ssh_host.as_deref().map(str::trim) {
            Some(host) if !host.is_empty() => {
                validate_tool_id(host).map_err(|_| format!("ssh_host 非法：{host}"))?
            }
            _ => return Err("远程工具（scope=remote）必须提供 ssh_host".to_string()),
        },
        ToolScope::Local => {}
    }
    Ok(())
}

pub fn normalize_cli_config(mut cfg: CliToolConfig) -> CliToolConfig {
    cfg.title = cfg.title.trim().to_string();
    cfg.description = cfg.description.trim().to_string();
    cfg.path = cfg.path.trim().to_string();
    cfg.args_template = cfg.args_template.trim().to_string();
    cfg.prompt_usage = cfg
        .prompt_usage
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.ssh_host = cfg
        .ssh_host
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    if cfg.scope == ToolScope::Local {
        cfg.ssh_host = None;
    }
    cfg.tags = normalize_tags(cfg.tags);
    cfg
}

pub fn normalize_tags(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for tag in raw {
        let trimmed = tag.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out
}

fn validate_optional_nonempty(raw: Option<&str>, label: &str) -> Result<(), String> {
    if let Some(value) = raw {
        if value.trim().is_empty() {
            return Err(format!("{label} 不能为空字符串"));
        }
        if value.chars().any(|ch| ch == '\0') {
            return Err(format!("{label} 不能包含 NUL 字符"));
        }
    }
    Ok(())
}

fn valid_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

pub fn validate_mcp_server_config(id: &str, cfg: &McpServerConfig) -> Result<(), String> {
    validate_tool_id(id).map_err(|err| err.replace("工具名称", "MCP server ID"))?;
    let title = cfg.title.trim();
    if title.chars().count() > MCP_SERVER_TITLE_MAX_CHARS {
        return Err(format!(
            "MCP server 标题过长：最多 {MCP_SERVER_TITLE_MAX_CHARS} 个字符"
        ));
    }
    if cfg.description.chars().count() > MCP_SERVER_DESCRIPTION_MAX_CHARS {
        return Err(format!(
            "MCP server 描述过长：最多 {MCP_SERVER_DESCRIPTION_MAX_CHARS} 个字符"
        ));
    }
    if !(MCP_TIMEOUT_MIN_SECS..=MCP_TIMEOUT_MAX_SECS).contains(&cfg.timeout_secs) {
        return Err(format!(
            "timeout_secs 必须在 {MCP_TIMEOUT_MIN_SECS} 到 {MCP_TIMEOUT_MAX_SECS} 之间"
        ));
    }
    if cfg.args.len() > 64 {
        return Err("args 最多允许 64 项".to_string());
    }
    for arg in &cfg.args {
        if arg.chars().count() > 4000 {
            return Err("args 单项过长：最多 4000 个字符".to_string());
        }
        if arg.chars().any(|ch| ch == '\0') {
            return Err("args 不能包含 NUL 字符".to_string());
        }
    }
    match cfg.transport {
        McpTransport::Stdio => {
            match cfg.path.as_deref().map(str::trim) {
                Some(path) if !path.is_empty() => {
                    if path.chars().count() > CLI_PATH_MAX_CHARS {
                        return Err(format!(
                            "MCP server path 过长：最多 {CLI_PATH_MAX_CHARS} 个字符"
                        ));
                    }
                    if path
                        .chars()
                        .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
                    {
                        return Err("MCP server path 不能包含控制字符".to_string());
                    }
                }
                _ => return Err("stdio MCP server 必须提供 path".to_string()),
            }
            validate_optional_nonempty(cfg.cwd.as_deref(), "cwd")?;
        }
        McpTransport::Http | McpTransport::Sse => {
            let url = cfg.url.as_deref().map(str::trim).unwrap_or("");
            if url.is_empty() {
                return Err(format!(
                    "{} MCP server 必须提供 url",
                    cfg.transport.as_str()
                ));
            }
            if !valid_http_url(url) {
                return Err("MCP server url 必须是有效的 http/https URL".to_string());
            }
        }
        McpTransport::SshStdio => {
            match cfg.path.as_deref().map(str::trim) {
                Some(path) if !path.is_empty() => {
                    if path
                        .chars()
                        .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
                    {
                        return Err("MCP server path 不能包含控制字符".to_string());
                    }
                }
                _ => return Err("ssh_stdio MCP server 必须提供远程 path".to_string()),
            }
            match cfg.ssh_host.as_deref().map(str::trim) {
                Some(host) if !host.is_empty() => {
                    validate_tool_id(host).map_err(|_| format!("ssh_host 非法：{host}"))?
                }
                _ => return Err("ssh_stdio MCP server 必须提供 ssh_host".to_string()),
            }
            validate_optional_nonempty(cfg.cwd.as_deref(), "cwd")?;
        }
    }
    if cfg.env.len() > 64 {
        return Err("env 最多允许 64 项".to_string());
    }
    for (key, value) in &cfg.env {
        if key.trim().is_empty() || key.contains('=') || key.contains('\0') {
            return Err(format!("env 键非法：{key}"));
        }
        if value.chars().any(|ch| ch == '\0') {
            return Err(format!("env 值不能包含 NUL 字符：{key}"));
        }
    }
    if cfg.headers.len() > 64 {
        return Err("headers 最多允许 64 项".to_string());
    }
    for (key, value) in &cfg.headers {
        if !valid_header_name(key.trim()) {
            return Err(format!("header 名称非法：{key}"));
        }
        if value
            .chars()
            .any(|ch| ch == '\r' || ch == '\n' || ch == '\0')
        {
            return Err(format!("header 值不能包含换行或 NUL：{key}"));
        }
    }
    Ok(())
}

pub fn normalize_mcp_server_config(mut cfg: McpServerConfig) -> McpServerConfig {
    cfg.title = cfg.title.trim().to_string();
    cfg.description = cfg.description.trim().to_string();
    cfg.path = cfg
        .path
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.cwd = cfg
        .cwd
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.url = cfg
        .url
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.ssh_host = cfg
        .ssh_host
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg
}

pub fn validate_ssh_host_id(id: &str) -> Result<(), String> {
    validate_tool_id(id).map_err(|err| err.replace("工具名称", "SSH 主机 ID"))?;
    if id == "local" {
        return Err("SSH 主机 ID 不能使用保留名 local".to_string());
    }
    Ok(())
}

pub fn normalize_ssh_host_config(mut cfg: SshHostConfig) -> SshHostConfig {
    cfg.title = cfg.title.trim().to_string();
    cfg.host = cfg.host.trim().to_string();
    cfg.user = cfg.user.trim().to_string();
    cfg.private_key_path = cfg
        .private_key_path
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty());
    cfg.password = cfg.password.filter(|s| !s.is_empty());
    cfg.key_passphrase = cfg.key_passphrase.filter(|s| !s.is_empty());
    cfg.sudo_password = cfg.sudo_password.filter(|s| !s.is_empty());
    cfg.workdir = cfg.workdir.trim().to_string();
    if cfg.workdir.is_empty() {
        cfg.workdir = SSH_DEFAULT_WORKDIR.to_string();
    }
    cfg.strict_host_key_checking = cfg.strict_host_key_checking.trim().to_string();
    if cfg.strict_host_key_checking.is_empty() {
        cfg.strict_host_key_checking = "accept-new".to_string();
    }
    cfg
}

pub fn validate_ssh_host_config(id: &str, cfg: &SshHostConfig) -> Result<(), String> {
    validate_ssh_host_id(id)?;
    let title = cfg.title.trim();
    if title.is_empty() {
        return Err("SSH 主机标题不能为空".to_string());
    }
    if title.chars().count() > CLI_TITLE_MAX_CHARS {
        return Err(format!(
            "SSH 主机标题过长：最多 {CLI_TITLE_MAX_CHARS} 个字符"
        ));
    }
    let host = cfg.host.trim();
    if host.is_empty() {
        return Err("SSH 主机地址不能为空".to_string());
    }
    if host.chars().count() > 255
        || host
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '/' || ch == '\\')
    {
        return Err("SSH 主机地址非法".to_string());
    }
    let user = cfg.user.trim();
    if user.is_empty() {
        return Err("SSH 用户名不能为空".to_string());
    }
    if user.chars().count() > 128
        || user
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '@' || ch == '/')
    {
        return Err("SSH 用户名非法".to_string());
    }
    if cfg.port == 0 {
        return Err("SSH 端口必须在 1 到 65535 之间".to_string());
    }
    if cfg.workdir.is_empty()
        || cfg.workdir.chars().count() > CLI_PATH_MAX_CHARS
        || cfg
            .workdir
            .chars()
            .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
    {
        return Err("SSH workdir 非法".to_string());
    }
    if !matches!(
        cfg.strict_host_key_checking.as_str(),
        "accept-new" | "yes" | "no"
    ) {
        return Err("strict_host_key_checking 必须是 accept-new、yes 或 no".to_string());
    }
    match cfg.auth {
        SshAuth::Password => {
            if let Some(password) = &cfg.password {
                if password.is_empty() {
                    return Err("SSH 密码不能为空字符串".to_string());
                }
            }
        }
        SshAuth::Key => {
            let key = cfg.private_key_path.as_deref().map(str::trim).unwrap_or("");
            if key.is_empty() {
                return Err("auth=key 时必须提供 private_key_path".to_string());
            }
            if key.chars().count() > CLI_PATH_MAX_CHARS
                || key.chars().any(|ch| ch == '\0' || ch == '\n')
            {
                return Err("private_key_path 非法".to_string());
            }
        }
    }
    Ok(())
}

pub fn load_tool_layer_at(path: &Path) -> ToolLayerConfig {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ToolLayerConfig::default();
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "无法读取工具配置文件，使用默认值");
            return ToolLayerConfig::default();
        }
    };
    let mut layer: ToolLayerConfig = match toml::from_str(&text) {
        Ok(layer) => layer,
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "工具配置文件格式错误，使用默认值");
            return ToolLayerConfig::default();
        }
    };
    layer.settings.disabled_builtins = normalize_name_list(layer.settings.disabled_builtins);
    layer.settings.disabled_mcp_tools = normalize_name_list(layer.settings.disabled_mcp_tools);
    let mut cleaned = ToolLayerConfig {
        settings: layer.settings,
        cli_tools: BTreeMap::new(),
        mcp_servers: BTreeMap::new(),
    };
    for (name, cfg) in layer.cli_tools {
        let cfg = normalize_cli_config(cfg);
        match validate_cli_config(&name, &cfg) {
            Ok(()) => {
                cleaned.cli_tools.insert(name, cfg);
            }
            Err(error) => {
                tracing::warn!(tool = %name, error = %error, "跳过非法 CLI 工具配置");
            }
        }
    }
    for (id, cfg) in layer.mcp_servers {
        let mut cfg = normalize_mcp_server_config(cfg);
        if cfg.title.is_empty() {
            cfg.title = id.clone();
        }
        match validate_mcp_server_config(&id, &cfg) {
            Ok(()) => {
                cleaned.mcp_servers.insert(id, cfg);
            }
            Err(error) => {
                tracing::warn!(server = %id, error = %error, "跳过非法 MCP server 配置");
            }
        }
    }
    cleaned
}

fn normalize_name_list(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out.sort();
    out
}

pub fn load_ssh_hosts_at(path: &Path) -> SshHostsConfig {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SshHostsConfig::default();
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "无法读取 SSH 主机配置，使用默认值");
            return SshHostsConfig::default();
        }
    };
    let mut hosts: SshHostsConfig = match toml::from_str(&text) {
        Ok(hosts) => hosts,
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "SSH 主机配置格式错误，使用默认值");
            return SshHostsConfig::default();
        }
    };
    hosts.local.sudo_password = hosts.local.sudo_password.filter(|s| !s.is_empty());
    let mut cleaned = SshHostsConfig {
        local: hosts.local,
        hosts: BTreeMap::new(),
    };
    for (id, cfg) in hosts.hosts {
        let mut cfg = normalize_ssh_host_config(cfg);
        if cfg.title.is_empty() {
            cfg.title = id.clone();
        }
        match validate_ssh_host_config(&id, &cfg) {
            Ok(()) => {
                cleaned.hosts.insert(id, cfg);
            }
            Err(error) => {
                tracing::warn!(host = %id, error = %error, "跳过非法 SSH 主机配置");
            }
        }
    }
    cleaned
}

pub fn load_tool_layer(config: &AppConfig) -> ToolLayerConfig {
    load_tool_layer_at(&tools_config_path(config))
}

pub fn load_ssh_hosts(config: &AppConfig) -> SshHostsConfig {
    load_ssh_hosts_at(&ssh_hosts_config_path(config))
}

/// Atomic write with mode `0600` (file + parent directory may need creation).
pub fn atomic_write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("无法创建配置目录 {}：{error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    let tmp = parent.join(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<(), std::io::Error> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|error| format!("写入配置文件失败（{}）：{error}", path.display()))
}

pub fn serialize_tool_layer(layer: &ToolLayerConfig) -> Result<String, String> {
    toml::to_string_pretty(layer).map_err(|error| format!("序列化工具配置失败：{error}"))
}

pub fn serialize_ssh_hosts(hosts: &SshHostsConfig) -> Result<String, String> {
    toml::to_string_pretty(hosts).map_err(|error| format!("序列化 SSH 主机配置失败：{error}"))
}

pub fn save_tool_layer_at(path: &Path, layer: &ToolLayerConfig) -> Result<(), String> {
    let text = serialize_tool_layer(layer)?;
    atomic_write_private(path, text.as_bytes())
}

pub fn save_ssh_hosts_at(path: &Path, hosts: &SshHostsConfig) -> Result<(), String> {
    let text = serialize_ssh_hosts(hosts)?;
    atomic_write_private(path, text.as_bytes())
}
