//! HTTP API for the professional security-tools layer:
//! - `/api/tools` CRUD, refresh, export, import and AI import prompt;
//! - `/api/ssh-hosts` CRUD, local sudo credential and connection test;
//! - `/api/mcp-servers` CRUD, discovery refresh/test.
//!
//! Secrets (SSH passwords/passphrases/sudo passwords, MCP env/header values)
//! are write-only and never returned by GET or error bodies. Tool/SSH configs
//! are persisted atomically with mode 0600 in `tools.toml` / `ssh_hosts.toml`.

use crate::engine::AppState;
use crate::error::{AppError, AppResult};
use crate::executor::shell::{self, ShellExit, ShellInput};
use crate::tools::mcp::McpToolInfo;
use crate::tools::ssh::{self, TempDirGuard};
use crate::tools::store::*;
use crate::tools::{is_builtin_tool_name, mcp_tool_id, ToolSource};
use crate::types::{ToolsResponse, ToolsSettingsView};
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, HOST};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn parse_json_as<T: DeserializeOwned>(
    payload: Result<Json<T>, JsonRejection>,
    code: &str,
) -> AppResult<T> {
    match payload {
        Ok(Json(value)) => Ok(value),
        Err(rejection) => Err(AppError::bad_request(
            code,
            format!("请求 JSON 无效：{}", rejection.body_text()),
        )),
    }
}

fn invalid_tool(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_tool", message)
}

fn invalid_ssh_host(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_ssh_host", message)
}

fn invalid_mcp_server(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_mcp_server", message)
}

fn invalid_import(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_import", message)
}

fn write_failed(message: String) -> AppError {
    AppError::new(500, "tool_config_write_failed", message)
}

fn require_field(value: Option<String>, field: &str) -> AppResult<String> {
    value.ok_or_else(|| invalid_tool(format!("缺少字段：{field}")))
}

fn trimmed_prompt_usage(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn flatten_double(value: Option<Option<String>>) -> Option<String> {
    value.and_then(|inner| inner)
}

fn tool_view(state: &Arc<AppState>, name: &str) -> Option<crate::types::ToolView> {
    let cfg = state.config_runtime.effective_snapshot();
    state
        .tools
        .status_views(&cfg)
        .into_iter()
        .find(|view| view.name == name)
}

fn current_layer(state: &Arc<AppState>) -> ToolLayerConfig {
    state.tools.layer()
}

fn ensure_ssh_host_exists(
    state: &Arc<AppState>,
    ssh_host: Option<&str>,
    owner: &str,
) -> AppResult<()> {
    let Some(host) = ssh_host.map(str::trim).filter(|host| !host.is_empty()) else {
        return Ok(());
    };
    if state.tools.ssh_hosts().hosts.contains_key(host) {
        Ok(())
    } else {
        Err(AppError::bad_request(
            "ssh_host_not_found",
            format!("{owner} 引用的 SSH 主机不存在：{host}"),
        ))
    }
}

fn local_sudo_configured(state: &Arc<AppState>) -> bool {
    state
        .tools
        .ssh_hosts()
        .local
        .sudo_password
        .as_deref()
        .is_some_and(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// /api/tools
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CreateToolRequest {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    scope: Option<String>,
    path: Option<String>,
    args_template: Option<String>,
    prompt_usage: Option<String>,
    timeout_secs: Option<u64>,
    requires_materials: Option<bool>,
    use_sudo: Option<bool>,
    ssh_host: Option<String>,
    enabled: Option<bool>,
    tags: Option<Vec<String>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct UpdateToolRequest {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    scope: Option<String>,
    path: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    args_template: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    prompt_usage: Option<Option<String>>,
    timeout_secs: Option<u64>,
    requires_materials: Option<bool>,
    use_sudo: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    ssh_host: Option<Option<String>>,
    enabled: Option<bool>,
    tags: Option<Vec<String>>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl UpdateToolRequest {
    fn has_non_enabled_fields(&self) -> bool {
        self.name.is_some()
            || self.title.is_some()
            || self.description.is_some()
            || self.scope.is_some()
            || self.path.is_some()
            || self.args_template.is_some()
            || self.prompt_usage.is_some()
            || self.timeout_secs.is_some()
            || self.requires_materials.is_some()
            || self.use_sudo.is_some()
            || self.ssh_host.is_some()
            || self.tags.is_some()
            || !self.extra.is_empty()
    }
}

pub async fn list_tools(State(state): State<Arc<AppState>>) -> Json<ToolsResponse> {
    let cfg = state.config_runtime.effective_snapshot();
    let tools = state.tools.status_views(&cfg);
    let layer = state.tools.layer();
    Json(ToolsResponse {
        count: tools.len(),
        settings: ToolsSettingsView {
            disabled_builtins: layer.settings.disabled_builtins,
            disabled_mcp_tools: layer.settings.disabled_mcp_tools,
            local_sudo_password_configured: local_sudo_configured(&state),
        },
        tools,
    })
}

pub async fn create_tool(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<CreateToolRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_tool")?;
    if !request.extra.is_empty() {
        let keys: Vec<&str> = request.extra.keys().map(String::as_str).collect();
        return Err(invalid_tool(format!(
            "请求包含未知字段：{}",
            keys.join(", ")
        )));
    }
    let name = require_field(request.name, "name")?.trim().to_string();
    let title = require_field(request.title, "title")?.trim().to_string();
    let description = require_field(request.description, "description")?
        .trim()
        .to_string();
    let scope_raw = require_field(request.scope, "scope")?;
    let scope =
        ToolScope::parse(&scope_raw).ok_or_else(|| invalid_tool("scope 必须是 local 或 remote"))?;
    let path = require_field(request.path, "path")?.trim().to_string();
    if name.is_empty() {
        return Err(invalid_tool("工具名称不能为空"));
    }
    if is_builtin_tool_name(&name) {
        return Err(AppError::bad_request(
            "tool_exists",
            format!("工具名称与内置工具重名：{name}"),
        ));
    }
    let layer = current_layer(&state);
    if layer.cli_tools.contains_key(&name) || state.tools.find_by_name(&name).is_some() {
        return Err(AppError::bad_request(
            "tool_exists",
            format!("工具已存在：{name}"),
        ));
    }
    let config = normalize_cli_config(CliToolConfig {
        title,
        description,
        scope,
        path,
        args_template: request.args_template.unwrap_or_default(),
        prompt_usage: trimmed_prompt_usage(request.prompt_usage),
        timeout_secs: request.timeout_secs.unwrap_or(CLI_TIMEOUT_DEFAULT_SECS),
        requires_materials: request.requires_materials.unwrap_or(true),
        use_sudo: request.use_sudo.unwrap_or(false),
        ssh_host: request
            .ssh_host
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty()),
        enabled: request.enabled.unwrap_or(true),
        tags: request.tags.unwrap_or_default(),
    });
    validate_cli_config(&name, &config).map_err(invalid_tool)?;
    if config.scope == ToolScope::Remote {
        ensure_ssh_host_exists(
            &state,
            config.ssh_host.as_deref(),
            &format!("CLI 工具 {name}"),
        )?;
    }
    let mut next = layer;
    next.cli_tools.insert(name.clone(), config);
    state.tools.save_layer(next).map_err(write_failed)?;
    let view = tool_view(&state, &name)
        .ok_or_else(|| AppError::internal("CLI 工具已写入但未出现在工具目录中"))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "ok": true, "tool": view })),
    )
        .into_response())
}

pub async fn update_tool(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    payload: Result<Json<UpdateToolRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_tool")?;
    let mut layer = current_layer(&state);

    if is_builtin_tool_name(&name) {
        return update_readonly_tool(&state, name, request, true, layer).await;
    }
    if layer.cli_tools.contains_key(&name) {
        if !request.extra.is_empty() {
            let keys: Vec<&str> = request.extra.keys().map(String::as_str).collect();
            return Err(invalid_tool(format!(
                "请求包含未知字段：{}",
                keys.join(", ")
            )));
        }
        if let Some(submitted) = &request.name {
            if submitted != &name {
                return Err(invalid_tool("工具名称不可修改"));
            }
        }
        let mut config = layer
            .cli_tools
            .get(&name)
            .cloned()
            .ok_or_else(|| AppError::internal("CLI 工具定义缺失"))?;
        if let Some(title) = request.title {
            config.title = title;
        }
        if let Some(description) = request.description {
            config.description = description;
        }
        if let Some(scope_raw) = request.scope {
            config.scope = ToolScope::parse(&scope_raw)
                .ok_or_else(|| invalid_tool("scope 必须是 local 或 remote"))?;
        }
        if let Some(path) = request.path {
            config.path = path;
        }
        if let Some(args_template) = request.args_template {
            config.args_template = args_template.unwrap_or_default();
        }
        if let Some(prompt_usage) = request.prompt_usage {
            config.prompt_usage = prompt_usage.and_then(|raw| {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            });
        }
        if let Some(timeout_secs) = request.timeout_secs {
            config.timeout_secs = timeout_secs;
        }
        if let Some(requires_materials) = request.requires_materials {
            config.requires_materials = requires_materials;
        }
        if let Some(use_sudo) = request.use_sudo {
            config.use_sudo = use_sudo;
        }
        if let Some(ssh_host) = request.ssh_host {
            config.ssh_host = ssh_host
                .map(|raw| raw.trim().to_string())
                .filter(|raw| !raw.is_empty());
        }
        if let Some(enabled) = request.enabled {
            config.enabled = enabled;
        }
        if let Some(tags) = request.tags {
            config.tags = tags;
        }
        let config = normalize_cli_config(config);
        validate_cli_config(&name, &config).map_err(invalid_tool)?;
        if config.scope == ToolScope::Remote {
            ensure_ssh_host_exists(
                &state,
                config.ssh_host.as_deref(),
                &format!("CLI 工具 {name}"),
            )?;
        }
        layer.cli_tools.insert(name.clone(), config);
        state.tools.save_layer(layer).map_err(write_failed)?;
        let view = tool_view(&state, &name)
            .ok_or_else(|| AppError::internal("CLI 工具已更新但未出现在工具目录中"))?;
        return Ok(Json(json!({ "ok": true, "tool": view })).into_response());
    }

    if let Some(spec) = state.tools.find_by_name(&name) {
        if spec.source == ToolSource::Mcp {
            return update_readonly_tool(&state, name, request, false, layer).await;
        }
    }
    Err(AppError::not_found(
        "tool_not_found",
        format!("未找到工具：{name}"),
    ))
}

async fn update_readonly_tool(
    state: &Arc<AppState>,
    name: String,
    request: UpdateToolRequest,
    builtin: bool,
    mut layer: ToolLayerConfig,
) -> AppResult<Response> {
    if request.has_non_enabled_fields() {
        return Err(AppError::bad_request(
            "tool_readonly",
            if builtin {
                "内置工具只能启用或禁用，不能修改其他字段"
            } else {
                "MCP 工具只能启用或禁用，请通过 MCP server 配置修改其他字段"
            },
        ));
    }
    let enabled = request
        .enabled
        .ok_or_else(|| invalid_tool("必须提供 enabled 布尔值"))?;
    if builtin {
        layer
            .settings
            .disabled_builtins
            .retain(|item| item != &name);
        if !enabled {
            layer.settings.disabled_builtins.push(name.clone());
        }
        layer.settings.disabled_builtins.sort();
        layer.settings.disabled_builtins.dedup();
    } else {
        layer
            .settings
            .disabled_mcp_tools
            .retain(|item| item != &name);
        if !enabled {
            layer.settings.disabled_mcp_tools.push(name.clone());
        }
        layer.settings.disabled_mcp_tools.sort();
        layer.settings.disabled_mcp_tools.dedup();
    }
    state.tools.save_layer(layer).map_err(write_failed)?;
    let view = tool_view(state, &name)
        .ok_or_else(|| AppError::internal("工具已更新但未出现在工具目录中"))?;
    Ok(Json(json!({ "ok": true, "tool": view })).into_response())
}

pub async fn delete_tool(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
) -> AppResult<Response> {
    if is_builtin_tool_name(&name) {
        return Err(AppError::bad_request(
            "builtin_tool",
            "内置工具不能删除，只能禁用",
        ));
    }
    let mut layer = current_layer(&state);
    if layer.cli_tools.contains_key(&name) {
        layer.cli_tools.remove(&name);
        state.tools.save_layer(layer).map_err(write_failed)?;
        return Ok(Json(json!({ "ok": true, "deleted": name })).into_response());
    }
    if let Some(spec) = state.tools.find_by_name(&name) {
        if spec.source == ToolSource::Mcp {
            return Err(AppError::bad_request(
                "tool_readonly",
                "MCP 工具不能单独删除，请禁用该工具或删除对应的 MCP server",
            ));
        }
    }
    Err(AppError::not_found(
        "tool_not_found",
        format!("未找到工具：{name}"),
    ))
}

pub async fn refresh_tools(State(state): State<Arc<AppState>>) -> AppResult<Response> {
    let results = state.tools.refresh_all_mcp(None).await;
    let servers: Vec<Value> = results
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "status": item.status,
                "tool_count": item.tool_count,
                "error": item.error,
            })
        })
        .collect();
    Ok(Json(json!({ "ok": true, "mcp_servers": servers })).into_response())
}

// ---------------------------------------------------------------------------
// /api/ssh-hosts
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SshHostRequest {
    id: Option<String>,
    title: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    auth: Option<String>,
    password: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    private_key_path: Option<Option<String>>,
    key_passphrase: Option<String>,
    sudo_password: Option<String>,
    workdir: Option<String>,
    strict_host_key_checking: Option<String>,
    enabled: Option<bool>,
    clear_password: Option<bool>,
    clear_key_passphrase: Option<bool>,
    clear_sudo_password: Option<bool>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LocalSudoRequest {
    sudo_password: Option<String>,
    clear_sudo_password: Option<bool>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn host_view(id: &str, cfg: &SshHostConfig) -> Value {
    json!({
        "id": id,
        "title": cfg.title,
        "host": cfg.host,
        "port": cfg.port,
        "user": cfg.user,
        "auth": cfg.auth.as_str(),
        "password_configured": cfg.password.as_deref().is_some_and(|s| !s.is_empty()),
        "private_key_path": cfg.private_key_path,
        "key_passphrase_configured": cfg.key_passphrase.as_deref().is_some_and(|s| !s.is_empty()),
        "sudo_password_configured": cfg.sudo_password.as_deref().is_some_and(|s| !s.is_empty()),
        "workdir": cfg.workdir,
        "strict_host_key_checking": cfg.strict_host_key_checking,
        "enabled": cfg.enabled,
    })
}

fn apply_secret_update(
    existing: Option<String>,
    incoming: Option<String>,
    clear: Option<bool>,
) -> Option<String> {
    if clear == Some(true) {
        return None;
    }
    match incoming {
        None => existing,
        Some(raw) if raw.is_empty() => None,
        Some(raw) => Some(raw),
    }
}

pub async fn list_ssh_hosts(State(state): State<Arc<AppState>>) -> AppResult<Response> {
    let hosts = state.tools.ssh_hosts();
    let items: Vec<Value> = hosts
        .hosts
        .iter()
        .map(|(id, cfg)| host_view(id, cfg))
        .collect();
    Ok(Json(json!({
        "count": items.len(),
        "local_sudo_password_configured": hosts
            .local
            .sudo_password
            .as_deref()
            .is_some_and(|s| !s.is_empty()),
        "hosts": items,
    }))
    .into_response())
}

pub async fn create_ssh_host(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<SshHostRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_ssh_host")?;
    if !request.extra.is_empty() {
        return Err(invalid_ssh_host("请求包含未知字段"));
    }
    let id = request
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid_ssh_host("缺少字段：id"))?
        .to_string();
    let mut hosts = state.tools.ssh_hosts();
    if hosts.hosts.contains_key(&id) {
        return Err(AppError::bad_request(
            "ssh_host_exists",
            format!("SSH 主机已存在：{id}"),
        ));
    }
    let auth = match request.auth.as_deref() {
        None => SshAuth::Password,
        Some(raw) => {
            SshAuth::parse(raw).ok_or_else(|| invalid_ssh_host("auth 必须是 password 或 key"))?
        }
    };
    let title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let config = normalize_ssh_host_config(SshHostConfig {
        title,
        host: request.host.unwrap_or_default(),
        port: request.port.unwrap_or(SSH_DEFAULT_PORT),
        user: request.user.unwrap_or_default(),
        auth,
        password: request.password.filter(|s| !s.is_empty()),
        private_key_path: flatten_double(request.private_key_path)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty()),
        key_passphrase: request.key_passphrase.filter(|s| !s.is_empty()),
        sudo_password: request.sudo_password.filter(|s| !s.is_empty()),
        workdir: request
            .workdir
            .unwrap_or_else(|| SSH_DEFAULT_WORKDIR.to_string()),
        strict_host_key_checking: request
            .strict_host_key_checking
            .unwrap_or_else(|| "accept-new".to_string()),
        enabled: request.enabled.unwrap_or(true),
    });
    validate_ssh_host_config(&id, &config).map_err(invalid_ssh_host)?;
    let view = host_view(&id, &config);
    hosts.hosts.insert(id, config);
    state.tools.save_hosts(hosts).map_err(write_failed)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "ok": true, "host": view })),
    )
        .into_response())
}

pub async fn update_ssh_host(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<SshHostRequest>, JsonRejection>,
) -> AppResult<Response> {
    if id == "local" {
        return Err(invalid_ssh_host(
            "本机 sudo 凭据请使用 PUT /api/ssh-hosts/local",
        ));
    }
    let request = parse_json_as(payload, "invalid_ssh_host")?;
    if !request.extra.is_empty() {
        return Err(invalid_ssh_host("请求包含未知字段"));
    }
    if let Some(submitted) = &request.id {
        if submitted.trim() != id {
            return Err(invalid_ssh_host("SSH 主机 ID 不可修改"));
        }
    }
    let mut hosts = state.tools.ssh_hosts();
    let Some(mut config) = hosts.hosts.get(&id).cloned() else {
        return Err(AppError::not_found(
            "ssh_host_not_found",
            format!("未找到 SSH 主机：{id}"),
        ));
    };
    if let Some(title) = request.title {
        config.title = title;
    }
    if let Some(host) = request.host {
        config.host = host;
    }
    if let Some(port) = request.port {
        config.port = port;
    }
    if let Some(user) = request.user {
        config.user = user;
    }
    if let Some(auth_raw) = request.auth {
        config.auth = SshAuth::parse(&auth_raw)
            .ok_or_else(|| invalid_ssh_host("auth 必须是 password 或 key"))?;
    }
    config.password =
        apply_secret_update(config.password, request.password, request.clear_password);
    config.key_passphrase = apply_secret_update(
        config.key_passphrase,
        request.key_passphrase,
        request.clear_key_passphrase,
    );
    config.sudo_password = apply_secret_update(
        config.sudo_password,
        request.sudo_password,
        request.clear_sudo_password,
    );
    if let Some(private_key_path) = request.private_key_path {
        config.private_key_path = private_key_path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
    }
    if let Some(workdir) = request.workdir {
        config.workdir = workdir;
    }
    if let Some(strict) = request.strict_host_key_checking {
        config.strict_host_key_checking = strict;
    }
    if let Some(enabled) = request.enabled {
        config.enabled = enabled;
    }
    let mut config = normalize_ssh_host_config(config);
    if config.title.is_empty() {
        config.title = id.clone();
    }
    validate_ssh_host_config(&id, &config).map_err(invalid_ssh_host)?;
    let view = host_view(&id, &config);
    hosts.hosts.insert(id, config);
    state.tools.save_hosts(hosts).map_err(write_failed)?;
    Ok(Json(json!({ "ok": true, "host": view })).into_response())
}

pub async fn delete_ssh_host(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let mut hosts = state.tools.ssh_hosts();
    if !hosts.hosts.contains_key(&id) {
        return Err(AppError::not_found(
            "ssh_host_not_found",
            format!("未找到 SSH 主机：{id}"),
        ));
    }
    let layer = current_layer(&state);
    let mut refs: Vec<String> = Vec::new();
    for (tool_name, tool) in &layer.cli_tools {
        if tool.ssh_host.as_deref() == Some(id.as_str()) {
            refs.push(format!("CLI 工具 {tool_name}"));
        }
    }
    for (server_id, server) in &layer.mcp_servers {
        if server.ssh_host.as_deref() == Some(id.as_str()) {
            refs.push(format!("MCP server {server_id}"));
        }
    }
    if !refs.is_empty() {
        return Err(AppError::new(
            409,
            "ssh_host_in_use",
            format!("SSH 主机 {id} 仍被引用，无法删除：{}", refs.join("、")),
        ));
    }
    hosts.hosts.remove(&id);
    state.tools.save_hosts(hosts).map_err(write_failed)?;
    Ok(Json(json!({ "ok": true, "deleted": id })).into_response())
}

pub async fn update_local_sudo(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<LocalSudoRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_ssh_host")?;
    if !request.extra.is_empty() {
        return Err(invalid_ssh_host("请求包含未知字段"));
    }
    let mut hosts = state.tools.ssh_hosts();
    hosts.local.sudo_password = apply_secret_update(
        hosts.local.sudo_password,
        request.sudo_password,
        request.clear_sudo_password,
    );
    let configured = hosts
        .local
        .sudo_password
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    state.tools.save_hosts(hosts).map_err(write_failed)?;
    Ok(Json(json!({
        "ok": true,
        "local_sudo_password_configured": configured,
    }))
    .into_response())
}

pub async fn test_ssh_host(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let hosts = state.tools.ssh_hosts();
    let Some(host) = hosts.hosts.get(&id).cloned() else {
        return Err(AppError::not_found(
            "ssh_host_not_found",
            format!("未找到 SSH 主机：{id}"),
        ));
    };
    let started = Instant::now();
    let temp = match TempDirGuard::new("baton-ssh-test") {
        Ok(temp) => temp,
        Err(err) => {
            return Ok(Json(json!({
                "ok": false,
                "error": err,
                "detail": err,
                "latency_ms": elapsed_ms(started),
            }))
            .into_response());
        }
    };
    let spec = match ssh::build_ssh_command(&host, "echo ok", &temp.path, None) {
        Ok(spec) => spec,
        Err(err) => {
            let latency = elapsed_ms(started);
            return Ok(Json(json!({
                "ok": false,
                "error": err,
                "detail": err,
                "latency_ms": latency,
            }))
            .into_response());
        }
    };
    let input = ShellInput {
        command: ssh::shell_command_line(&spec),
        timeout_secs: SSH_CONNECT_TIMEOUT_SECS.max(5),
    };
    let run = shell::run_with_stdin(
        &input,
        &temp.path,
        &temp.path,
        state.config.output_limit_bytes.min(64 * 1024),
        &CancellationToken::new(),
        None,
        &spec.env,
    )
    .await;
    let latency = elapsed_ms(started);
    let stdout = ssh::redact_secrets(&run.stdout.text(), &spec.secrets);
    let stderr = ssh::redact_secrets(&run.stderr.text(), &spec.secrets);
    drop(spec);
    if run.exit == ShellExit::Success {
        let detail = if stdout.trim().is_empty() {
            "连接成功".to_string()
        } else {
            stdout.trim().to_string()
        };
        Ok(Json(json!({
            "ok": true,
            "detail": detail,
            "latency_ms": latency,
        }))
        .into_response())
    } else {
        let exit_desc = match &run.exit {
            ShellExit::ExitCode(code) => format!("退出码 {code}"),
            ShellExit::Signaled(Some(sig)) => format!("被信号 {sig} 终止"),
            ShellExit::Signaled(None) => "被信号终止".to_string(),
            ShellExit::Timeout => "连接超时".to_string(),
            ShellExit::Cancelled => "已取消".to_string(),
            ShellExit::SpawnFailed(message) => format!("启动失败：{message}"),
            ShellExit::IoError(message) => format!("等待失败：{message}"),
            ShellExit::Success => "连接成功".to_string(),
        };
        let mut parts = vec![format!("SSH 连接测试失败：{exit_desc}")];
        if !stderr.trim().is_empty() {
            parts.push(stderr.trim().chars().take(500).collect());
        } else if !stdout.trim().is_empty() {
            parts.push(stdout.trim().chars().take(500).collect());
        }
        let error = parts.join("；");
        Ok(Json(json!({
            "ok": false,
            "error": error,
            "detail": error,
            "latency_ms": latency,
        }))
        .into_response())
    }
}

// ---------------------------------------------------------------------------
// /api/mcp-servers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct McpServerRequest {
    id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    transport: Option<String>,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    path: Option<Option<String>>,
    args: Option<Vec<String>>,
    #[serde(default, deserialize_with = "double_option")]
    cwd: Option<Option<String>>,
    env: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "double_option")]
    url: Option<Option<String>>,
    headers: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "double_option")]
    ssh_host: Option<Option<String>>,
    timeout_secs: Option<u64>,
    clear_env: Option<bool>,
    clear_headers: Option<bool>,
    clear_args: Option<bool>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn mcp_server_view(state: &Arc<AppState>, id: &str) -> Option<Value> {
    let layer = state.tools.layer();
    let server = layer.mcp_servers.get(id)?;
    let disc = state.tools.mcp_state(id).unwrap_or_default();
    let server_title = if server.title.trim().is_empty() {
        id
    } else {
        server.title.trim()
    };
    let tools: Vec<Value> = disc
        .tools
        .iter()
        .map(|tool| {
            let composite = mcp_tool_id(id, &tool.name);
            let enabled = server.enabled && !layer.settings.disabled_mcp_tools.contains(&composite);
            let available = enabled && disc.status == "ok";
            json!({
                "name": tool.name,
                "id": composite,
                "title": format!("{server_title} / {}", tool.name),
                "enabled": enabled,
                "available": available,
                "description": tool.description,
            })
        })
        .collect();
    Some(json!({
        "id": id,
        "title": server.title,
        "description": server.description,
        "transport": server.transport.as_str(),
        "enabled": server.enabled,
        "path": server.path,
        "args": server.args,
        "cwd": server.cwd,
        "url": server.url,
        "ssh_host": server.ssh_host,
        "timeout_secs": server.timeout_secs,
        "env_keys": server.env.keys().cloned().collect::<Vec<_>>(),
        "header_keys": server.headers.keys().cloned().collect::<Vec<_>>(),
        "env_configured": !server.env.is_empty(),
        "headers_configured": !server.headers.is_empty(),
        "status": disc.status,
        "error": disc.error,
        "tools": tools,
    }))
}

fn discovery_tools_json(tools: &[McpToolInfo]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.input_schema,
            })
        })
        .collect()
}

fn discovered_json(tools: &[McpToolInfo]) -> Value {
    json!({
        "count": tools.len(),
        "tools": discovery_tools_json(tools),
    })
}

pub async fn list_mcp_servers(State(state): State<Arc<AppState>>) -> AppResult<Response> {
    let layer = state.tools.layer();
    let servers: Vec<Value> = layer
        .mcp_servers
        .keys()
        .filter_map(|id| mcp_server_view(&state, id))
        .collect();
    Ok(Json(json!({
        "count": servers.len(),
        "servers": servers,
    }))
    .into_response())
}

pub async fn create_mcp_server(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<McpServerRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_mcp_server")?;
    if !request.extra.is_empty() {
        return Err(invalid_mcp_server("请求包含未知字段"));
    }
    let id = request
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid_mcp_server("缺少字段：id"))?
        .to_string();
    let transport_raw = request
        .transport
        .as_deref()
        .ok_or_else(|| invalid_mcp_server("缺少字段：transport"))?;
    let transport = McpTransport::parse(transport_raw)
        .ok_or_else(|| invalid_mcp_server("transport 必须是 stdio、http、sse 或 ssh_stdio"))?;
    let mut layer = current_layer(&state);
    if layer.mcp_servers.contains_key(&id) {
        return Err(AppError::bad_request(
            "mcp_server_exists",
            format!("MCP server 已存在：{id}"),
        ));
    }
    let title = request
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let config = normalize_mcp_server_config(McpServerConfig {
        title,
        description: request.description.unwrap_or_default(),
        transport,
        enabled: request.enabled.unwrap_or(true),
        path: flatten_double(request.path),
        args: request.args.unwrap_or_default(),
        cwd: flatten_double(request.cwd),
        env: request.env.unwrap_or_default(),
        url: flatten_double(request.url),
        headers: request.headers.unwrap_or_default(),
        ssh_host: flatten_double(request.ssh_host),
        timeout_secs: request.timeout_secs.unwrap_or(MCP_TIMEOUT_DEFAULT_SECS),
    });
    validate_mcp_server_config(&id, &config).map_err(invalid_mcp_server)?;
    if config.transport == McpTransport::SshStdio {
        ensure_ssh_host_exists(
            &state,
            config.ssh_host.as_deref(),
            &format!("MCP server {id}"),
        )?;
    }
    layer.mcp_servers.insert(id.clone(), config.clone());
    state.tools.save_layer(layer).map_err(write_failed)?;
    let discovery = if config.enabled {
        state.tools.discover_server(&id, None).await
    } else {
        state.tools.mark_mcp_unknown(&id);
        Ok(Vec::new())
    };
    let (tools, discovery_error) = match discovery {
        Ok(tools) => (tools, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let server = mcp_server_view(&state, &id)
        .ok_or_else(|| AppError::internal("MCP server 已写入但未出现在目录中"))?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "server": server,
            "discovered": discovered_json(&tools),
            "discovery_error": discovery_error,
        })),
    )
        .into_response())
}

pub async fn update_mcp_server(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    payload: Result<Json<McpServerRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json_as(payload, "invalid_mcp_server")?;
    if !request.extra.is_empty() {
        return Err(invalid_mcp_server("请求包含未知字段"));
    }
    if let Some(submitted) = &request.id {
        if submitted.trim() != id {
            return Err(invalid_mcp_server("MCP server ID 不可修改"));
        }
    }
    let mut layer = current_layer(&state);
    let Some(mut config) = layer.mcp_servers.get(&id).cloned() else {
        return Err(AppError::not_found(
            "mcp_server_not_found",
            format!("未找到 MCP server：{id}"),
        ));
    };
    if let Some(title) = request.title {
        config.title = title;
    }
    if let Some(description) = request.description {
        config.description = description;
    }
    if let Some(transport_raw) = request.transport {
        config.transport = McpTransport::parse(&transport_raw)
            .ok_or_else(|| invalid_mcp_server("transport 必须是 stdio、http、sse 或 ssh_stdio"))?;
    }
    if let Some(enabled) = request.enabled {
        config.enabled = enabled;
    }
    if let Some(path) = request.path {
        config.path = path;
    }
    if request.clear_args == Some(true) {
        config.args.clear();
    }
    if let Some(args) = request.args {
        config.args = args;
    }
    if let Some(cwd) = request.cwd {
        config.cwd = cwd;
    }
    if request.clear_env == Some(true) {
        config.env.clear();
    }
    if let Some(env) = request.env {
        config.env = env;
    }
    if let Some(url) = request.url {
        config.url = url;
    }
    if request.clear_headers == Some(true) {
        config.headers.clear();
    }
    if let Some(headers) = request.headers {
        config.headers = headers;
    }
    if let Some(ssh_host) = request.ssh_host {
        config.ssh_host = ssh_host;
    }
    if let Some(timeout_secs) = request.timeout_secs {
        config.timeout_secs = timeout_secs;
    }
    let mut config = normalize_mcp_server_config(config);
    if config.title.is_empty() {
        config.title = id.clone();
    }
    validate_mcp_server_config(&id, &config).map_err(invalid_mcp_server)?;
    if config.transport == McpTransport::SshStdio {
        ensure_ssh_host_exists(
            &state,
            config.ssh_host.as_deref(),
            &format!("MCP server {id}"),
        )?;
    }
    let enabled = config.enabled;
    layer.mcp_servers.insert(id.clone(), config);
    state.tools.save_layer(layer).map_err(write_failed)?;
    let discovery = if enabled {
        state.tools.discover_server(&id, None).await
    } else {
        // Keep any cached tools (disabled) so /api/tools can still show them
        // as unavailable until the server is re-enabled.
        Ok(Vec::new())
    };
    let (tools, discovery_error) = match discovery {
        Ok(tools) => (tools, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let server = mcp_server_view(&state, &id)
        .ok_or_else(|| AppError::internal("MCP server 已更新但未出现在目录中"))?;
    Ok(Json(json!({
        "ok": true,
        "server": server,
        "discovered": discovered_json(&tools),
        "discovery_error": discovery_error,
    }))
    .into_response())
}

pub async fn delete_mcp_server(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Response> {
    let mut layer = current_layer(&state);
    if !layer.mcp_servers.contains_key(&id) {
        return Err(AppError::not_found(
            "mcp_server_not_found",
            format!("未找到 MCP server：{id}"),
        ));
    }
    layer.mcp_servers.remove(&id);
    let prefix = format!("mcp__{id}__");
    layer
        .settings
        .disabled_mcp_tools
        .retain(|tool| !tool.starts_with(&prefix));
    state.tools.save_layer(layer).map_err(write_failed)?;
    Ok(Json(json!({ "ok": true, "deleted": id })).into_response())
}

pub async fn test_mcp_server(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> AppResult<Response> {
    if !state.tools.layer().mcp_servers.contains_key(&id) {
        return Err(AppError::not_found(
            "mcp_server_not_found",
            format!("未找到 MCP server：{id}"),
        ));
    }
    let started = Instant::now();
    let result = state.tools.discover_server(&id, None).await;
    let latency = elapsed_ms(started);
    match result {
        Ok(tools) => Ok(Json(json!({
            "ok": true,
            "detail": format!("连接成功，发现 {} 个工具", tools.len()),
            "tools": discovery_tools_json(&tools),
            "latency_ms": latency,
        }))
        .into_response()),
        Err(error) => Ok(Json(json!({
            "ok": false,
            "error": error,
            "detail": error,
            "latency_ms": latency,
        }))
        .into_response()),
    }
}

// ---------------------------------------------------------------------------
// /api/tools/export, /api/tools/import, /api/tools/import-prompt
// ---------------------------------------------------------------------------

pub async fn export_tools(State(state): State<Arc<AppState>>) -> AppResult<Response> {
    let layer = state.tools.layer();
    let hosts = state.tools.ssh_hosts();
    let ssh_hosts: Vec<Value> = hosts
        .hosts
        .iter()
        .map(|(id, cfg)| {
            json!({
                "id": id,
                "title": cfg.title,
                "host": cfg.host,
                "port": cfg.port,
                "user": cfg.user,
                "auth": cfg.auth.as_str(),
                "private_key_path": cfg.private_key_path,
                "workdir": cfg.workdir,
                "strict_host_key_checking": cfg.strict_host_key_checking,
                "enabled": cfg.enabled,
            })
        })
        .collect();
    let cli_tools: Vec<Value> = layer
        .cli_tools
        .iter()
        .map(|(name, cfg)| {
            let prompt_usage = cfg.prompt_usage.clone().unwrap_or_else(|| {
                let fields =
                    crate::tools::parse_command_template(&cfg.args_template).unwrap_or_default();
                crate::tools::auto_prompt_usage(&fields, &cfg.description)
            });
            json!({
                "name": name,
                "title": cfg.title,
                "description": cfg.description,
                "scope": cfg.scope.as_str(),
                "path": cfg.path,
                "args_template": cfg.args_template,
                "prompt_usage": prompt_usage,
                "timeout_secs": cfg.timeout_secs,
                "requires_materials": cfg.requires_materials,
                "use_sudo": cfg.use_sudo,
                "ssh_host": cfg.ssh_host,
                "enabled": cfg.enabled,
                "tags": cfg.tags,
            })
        })
        .collect();
    let mcp_servers: Vec<Value> = layer
        .mcp_servers
        .iter()
        .map(|(id, cfg)| {
            json!({
                "id": id,
                "title": cfg.title,
                "description": cfg.description,
                "transport": cfg.transport.as_str(),
                "enabled": cfg.enabled,
                "path": cfg.path,
                "args": cfg.args,
                "cwd": cfg.cwd,
                "url": cfg.url,
                "ssh_host": cfg.ssh_host,
                "timeout_secs": cfg.timeout_secs,
                "env_keys": cfg.env.keys().cloned().collect::<Vec<_>>(),
                "header_keys": cfg.headers.keys().cloned().collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(Json(json!({
        "schema": "baton-tools/v1",
        "ssh_hosts": ssh_hosts,
        "cli_tools": cli_tools,
        "mcp_servers": mcp_servers,
    }))
    .into_response())
}

pub async fn import_prompt() -> AppResult<Response> {
    Ok(Json(json!({ "prompt": IMPORT_PROMPT })).into_response())
}

const AGENT_TOOLS_GUIDE: &str = include_str!("../docs/AGENT_TOOLS_GUIDE.md");
const DEFAULT_GUIDE_BASE_URL: &str = "http://127.0.0.1:8787";

fn is_valid_guide_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if !host
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':' | '[' | ']'))
    {
        return false;
    }
    let Ok(url) = url::Url::parse(&format!("http://{host}")) else {
        return false;
    };
    url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn guide_base_url(headers: &HeaderMap) -> String {
    let Some(host) = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|host| is_valid_guide_host(host))
    else {
        return DEFAULT_GUIDE_BASE_URL.to_string();
    };
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| value.eq_ignore_ascii_case("http") || value.eq_ignore_ascii_case("https"))
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "http".to_string());
    format!("{scheme}://{host}")
}

/// `GET /api/tools/agent-guide`: embed `docs/AGENT_TOOLS_GUIDE.md` with the
/// serving base URL substituted from the request `Host` header. Only valid,
/// simple host values are accepted; anything else falls back to the default
/// loopback address so header injection cannot alter the generated guide.
pub async fn agent_guide(headers: HeaderMap) -> Response {
    let base = guide_base_url(&headers);
    let body = AGENT_TOOLS_GUIDE.replace("{{BATON_BASE_URL}}", &base);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/markdown; charset=utf-8")
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

const IMPORT_PROMPT: &str = r#"你是安全工具采集助手。请检查当前这台机器（以及用户明确授权你检查的远程机器）上可用的 CTF / 安全分析 CLI 工具和 MCP 配置，并按 Baton 规定的格式输出一个 JSON 对象，供用户在 Baton 中一键导入。

## 任务
1. 检查本机上真实存在、可直接运行的安全 / CTF CLI 工具：确认其绝对路径（如 /usr/bin/python3、/usr/local/bin/checksec、/opt/ida/idat64 等）、版本和常用参数用法。
2. 检查本机上可用的 MCP server 配置（例如 Claude Desktop / 其他客户端的 mcpServers 配置），转换成下面的 mcp_servers 格式；只输出 env/headers 的键名（env_keys/header_keys），不要输出密钥值。
3. 只描述你实际验证存在的内容，禁止编造不存在的路径、工具或参数。

## 输出格式（baton-tools/v1）
严格只输出一个 JSON 对象，不要输出 Markdown 代码围栏，不要输出任何额外解释或前后文字。JSON 顶层结构如下：

{
  "schema": "baton-tools/v1",
  "ssh_hosts": [],
  "cli_tools": [
    {
      "name": "checksec",
      "title": "Checksec 检查",
      "description": "检查 ELF 二进制保护机制",
      "scope": "local",
      "path": "/usr/bin/checksec",
      "args_template": "--file={filename} --output={format}",
      "prompt_usage": "{\"filename\":\"目标 ELF 文件\",\"format\":\"json\"}；检查 ELF 保护机制",
      "timeout_secs": 30,
      "requires_materials": true,
      "use_sudo": false,
      "ssh_host": null,
      "enabled": true,
      "tags": ["binary", "pwn"]
    }
  ],
  "mcp_servers": []
}

## 字段规则
- cli_tools 每项：
  - `name`：工具唯一 ID，必须匹配 `^[a-z][a-z0-9_-]{0,47}$`，不能与内置工具（text_analysis、inspect、shell、search、fingerprint、dialogue、model_probe、remote_probe、read_evidence）重名，也不能以 `mcp__` 开头。
  - `title`：中文/英文显示名（≤100 字符）；`description`：用途说明（≤1000 字符）。
  - `scope`：`"local"` 表示本机执行；`"remote"` 表示通过 SSH 在远程主机执行（此时必须填写 `ssh_host`）。
  - `path`：可执行文件路径（本地或远程上的路径，必填，≤1024 字符）。如果工具是 `python3 /path/script.py` 这种形式，请把 path 设为 `/usr/bin/python3`，把脚本路径和参数放进 `args_template`。
  - `args_template`：命令参数模板（≤4000 字符）。使用 `{field}` 作为输入占位符，例如 `--file={filename} --output={format}`；占位符字段名必须匹配 `[A-Za-z_][A-Za-z0-9_]*`，不能使用 `_tool`，不能有空 `{}` 或未闭合花括号。运行时每个占位符值都会做 POSIX shell 单引号转义。
  - `prompt_usage`：给模型看的调用说明；省略时 Baton 自动生成。
  - `timeout_secs`：1 到 600，默认 60。
  - `requires_materials`：是否需要题目材料副本（默认 true）。
  - `use_sudo`：是否通过 sudo 提权执行（默认 false）。
  - `ssh_host`：remote 工具引用的 SSH 主机 ID（local 工具为 null）。
  - `enabled`：是否启用；`tags`：字符串标签数组。
- ssh_hosts：如无远程主机请填空数组 `[]`。每项包含 `id/title/host/port/user/auth/private_key_path/workdir/strict_host_key_checking/enabled`；**不要输出任何密码、sudo 密码或密钥口令**（密码字段留空或直接省略）。
- mcp_servers：本地 stdio server 使用 `transport:"stdio"`、`path`（命令/可执行文件路径）、`args`（字符串数组）、可选 `cwd`；远程 HTTP/SSE 使用 `transport:"http"` 或 `"sse"` 和 `url`；远程 SSH stdio 使用 `transport:"ssh_stdio"`、`path`、`ssh_host`。敏感环境变量/请求头只列键名，用 `env_keys` / `header_keys` 表示，**禁止输出 env 或 headers 的值**。也可以额外提供 Claude Desktop 风格的顶层 `"mcpServers": {"名字": {"command": "npx", "args": [...]}}`。

## 常见工具参考（仅当真实存在时填写）
IDA（如 idat64 / ida64 批处理模式）、Ghidra（analyzeHeadless）、gdb、sqlmap、checksec、strings、readelf、objdump、nm、binwalk、exiftool、file、nmap、ffuf / gobuster、hashcat、john、python3、radare2 / r2、ROPgadget、one_gadget、z3 等。请给出真实绝对路径和常用参数模板，不要编造。

再次强调：只输出一个合法 JSON 对象，不要 Markdown 围栏，不要解释文字，不要输出任何密码或密钥值。"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conflict {
    Skip,
    Overwrite,
    Rename,
}

#[derive(Default)]
struct SectionSummary {
    created: usize,
    updated: usize,
    skipped: usize,
    renamed: Vec<String>,
    errors: Vec<Value>,
}

impl SectionSummary {
    fn push_error(&mut self, index: usize, id: Option<&str>, message: impl Into<String>) {
        self.errors.push(json!({
            "index": index,
            "id": id,
            "message": message.into(),
        }));
    }

    fn to_json(&self) -> Value {
        json!({
            "created": self.created,
            "updated": self.updated,
            "skipped": self.skipped,
            "renamed": self.renamed,
            "errors": self.errors,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ImportSshHostItem {
    id: Option<String>,
    title: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    auth: Option<String>,
    password: Option<String>,
    private_key_path: Option<String>,
    key_passphrase: Option<String>,
    sudo_password: Option<String>,
    workdir: Option<String>,
    strict_host_key_checking: Option<String>,
    enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ImportCliItem {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    scope: Option<String>,
    path: Option<String>,
    args_template: Option<String>,
    prompt_usage: Option<String>,
    timeout_secs: Option<u64>,
    requires_materials: Option<bool>,
    use_sudo: Option<bool>,
    ssh_host: Option<String>,
    enabled: Option<bool>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ImportMcpItem {
    id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    transport: Option<String>,
    enabled: Option<bool>,
    path: Option<String>,
    args: Option<Vec<String>>,
    cwd: Option<String>,
    env: Option<BTreeMap<String, String>>,
    url: Option<String>,
    headers: Option<BTreeMap<String, String>>,
    ssh_host: Option<String>,
    timeout_secs: Option<u64>,
}

fn parse_import_ssh_host(item: &Value) -> Result<(String, SshHostConfig), String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "SSH 主机项必须是对象".to_string())?;
    let parsed: ImportSshHostItem = serde_json::from_value(Value::Object(obj.clone()))
        .map_err(|error| format!("SSH 主机字段无效：{error}"))?;
    let id = parsed
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "缺少字段：id".to_string())?
        .to_string();
    validate_ssh_host_id(&id).map_err(|err| err.replace("SSH 主机 ID ", "ID "))?;
    let auth = match parsed.auth.as_deref() {
        None => SshAuth::Password,
        Some(raw) => {
            SshAuth::parse(raw).ok_or_else(|| "auth 必须是 password 或 key".to_string())?
        }
    };
    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let config = normalize_ssh_host_config(SshHostConfig {
        title,
        host: parsed.host.unwrap_or_default(),
        port: parsed.port.unwrap_or(SSH_DEFAULT_PORT),
        user: parsed.user.unwrap_or_default(),
        auth,
        password: parsed.password.filter(|s| !s.is_empty()),
        private_key_path: parsed
            .private_key_path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty()),
        key_passphrase: parsed.key_passphrase.filter(|s| !s.is_empty()),
        sudo_password: parsed.sudo_password.filter(|s| !s.is_empty()),
        workdir: parsed
            .workdir
            .unwrap_or_else(|| SSH_DEFAULT_WORKDIR.to_string()),
        strict_host_key_checking: parsed
            .strict_host_key_checking
            .unwrap_or_else(|| "accept-new".to_string()),
        enabled: parsed.enabled.unwrap_or(true),
    });
    validate_ssh_host_config(&id, &config)?;
    Ok((id, config))
}

fn parse_import_cli(item: &Value) -> Result<(String, CliToolConfig), String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "CLI 工具项必须是对象".to_string())?;
    let parsed: ImportCliItem = serde_json::from_value(Value::Object(obj.clone()))
        .map_err(|error| format!("CLI 工具字段无效：{error}"))?;
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "缺少字段：name".to_string())?
        .to_string();
    validate_cli_tool_name(&name)?;
    let scope_raw = parsed
        .scope
        .as_deref()
        .ok_or_else(|| "缺少字段：scope".to_string())?;
    let scope =
        ToolScope::parse(scope_raw).ok_or_else(|| "scope 必须是 local 或 remote".to_string())?;
    let config = normalize_cli_config(CliToolConfig {
        title: parsed.title.unwrap_or_default(),
        description: parsed.description.unwrap_or_default(),
        scope,
        path: parsed.path.unwrap_or_default(),
        args_template: parsed.args_template.unwrap_or_default(),
        prompt_usage: trimmed_prompt_usage(parsed.prompt_usage),
        timeout_secs: parsed.timeout_secs.unwrap_or(CLI_TIMEOUT_DEFAULT_SECS),
        requires_materials: parsed.requires_materials.unwrap_or(true),
        use_sudo: parsed.use_sudo.unwrap_or(false),
        ssh_host: parsed
            .ssh_host
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty()),
        enabled: parsed.enabled.unwrap_or(true),
        tags: parsed.tags.unwrap_or_default(),
    });
    validate_cli_config(&name, &config)?;
    Ok((name, config))
}

fn parse_import_mcp(item: &Value) -> Result<(String, McpServerConfig), String> {
    let obj = item
        .as_object()
        .ok_or_else(|| "MCP server 项必须是对象".to_string())?;
    let parsed: ImportMcpItem = serde_json::from_value(Value::Object(obj.clone()))
        .map_err(|error| format!("MCP server 字段无效：{error}"))?;
    let id = parsed
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "缺少字段：id".to_string())?
        .to_string();
    validate_tool_id(&id).map_err(|err| err.replace("工具名称", "MCP server ID"))?;
    let transport_raw = parsed
        .transport
        .as_deref()
        .ok_or_else(|| "缺少字段：transport".to_string())?;
    let transport = McpTransport::parse(transport_raw)
        .ok_or_else(|| "transport 必须是 stdio、http、sse 或 ssh_stdio".to_string())?;
    let title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let config = normalize_mcp_server_config(McpServerConfig {
        title,
        description: parsed.description.unwrap_or_default(),
        transport,
        enabled: parsed.enabled.unwrap_or(true),
        path: parsed.path,
        args: parsed.args.unwrap_or_default(),
        cwd: parsed.cwd,
        env: parsed.env.unwrap_or_default(),
        url: parsed.url,
        headers: parsed.headers.unwrap_or_default(),
        ssh_host: parsed.ssh_host,
        timeout_secs: parsed.timeout_secs.unwrap_or(MCP_TIMEOUT_DEFAULT_SECS),
    });
    validate_mcp_server_config(&id, &config)?;
    Ok((id, config))
}

fn claude_mcp_servers(value: &Value) -> Result<Vec<Value>, AppError> {
    let Some(obj) = value.as_object() else {
        return Err(invalid_import("mcpServers 必须是对象"));
    };
    let mut out = Vec::new();
    for (id, entry) in obj {
        let mut map = Map::new();
        map.insert("id".to_string(), Value::String(id.clone()));
        if let Some(entry_obj) = entry.as_object() {
            if let Some(title) = entry_obj.get("title") {
                map.insert("title".to_string(), title.clone());
            }
            if let Some(description) = entry_obj.get("description") {
                map.insert("description".to_string(), description.clone());
            }
            let has_command = entry_obj.get("command").is_some();
            if let Some(command) = entry_obj.get("command") {
                map.insert("path".to_string(), command.clone());
            }
            if let Some(url) = entry_obj.get("url") {
                map.insert("url".to_string(), url.clone());
            }
            let transport = entry_obj
                .get("transport")
                .or_else(|| entry_obj.get("type"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    if has_command {
                        Some("stdio".to_string())
                    } else if entry_obj.get("url").is_some() {
                        Some("http".to_string())
                    } else {
                        None
                    }
                });
            if let Some(transport) = transport {
                map.insert("transport".to_string(), Value::String(transport));
            }
            for key in ["args", "cwd", "env", "headers", "ssh_host", "timeout_secs"] {
                if let Some(field) = entry_obj.get(key) {
                    map.insert(key.to_string(), field.clone());
                }
            }
            let enabled = entry_obj
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    !entry_obj
                        .get("disabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });
            map.insert("enabled".to_string(), Value::Bool(enabled));
        }
        out.push(Value::Object(map));
    }
    Ok(out)
}

fn rename_candidate(base: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    for n in 2..=9999u32 {
        let suffix = format!("-{n}");
        let max_base = TOOL_ID_MAX_LEN.saturating_sub(suffix.len());
        let trimmed: String = base.chars().take(max_base).collect();
        let candidate = format!("{trimmed}{suffix}");
        if !exists(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Import overwrite preserves previously stored secrets when the incoming
/// value is missing, null, empty/whitespace-only, or an empty map. Import has
/// no explicit "clear secret" semantics; clearing uses the dedicated CRUD API.
fn preserve_ssh_secrets(config: &mut SshHostConfig, existing: &SshHostConfig) {
    let is_blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(|text| text.trim().is_empty())
            .unwrap_or(true)
    };
    if is_blank(&config.password) {
        config.password = existing.password.clone();
    }
    if is_blank(&config.key_passphrase) {
        config.key_passphrase = existing.key_passphrase.clone();
    }
    if is_blank(&config.sudo_password) {
        config.sudo_password = existing.sudo_password.clone();
    }
}

fn preserve_mcp_secret_map(
    new_map: &mut BTreeMap<String, String>,
    existing: &BTreeMap<String, String>,
) {
    if new_map.is_empty() {
        *new_map = existing.clone();
        return;
    }
    for (key, new_value) in new_map.iter_mut() {
        if new_value.trim().is_empty() {
            if let Some(old_value) = existing.get(key) {
                *new_value = old_value.clone();
            }
        }
    }
}

pub async fn import_tools(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<Value>, JsonRejection>,
) -> AppResult<Response> {
    let value = match payload {
        Ok(Json(value)) => value,
        Err(rejection) => {
            return Err(invalid_import(format!(
                "请求 JSON 无效：{}",
                rejection.body_text()
            )));
        }
    };
    let Some(obj) = value.as_object() else {
        return Err(invalid_import("导入内容必须是 JSON 对象"));
    };
    if let Some(schema) = obj.get("schema") {
        match schema.as_str() {
            Some("baton-tools/v1") => {}
            _ => return Err(invalid_import("仅支持 schema = baton-tools/v1")),
        }
    }
    let dry_run = match obj.get("dry_run") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid_import("dry_run 必须是布尔值")),
    };
    let conflict = match obj.get("conflict") {
        None | Some(Value::Null) => Conflict::Skip,
        Some(Value::String(raw)) => match raw.trim() {
            "skip" => Conflict::Skip,
            "overwrite" => Conflict::Overwrite,
            "rename" => Conflict::Rename,
            _ => return Err(invalid_import("conflict 必须是 skip、overwrite 或 rename")),
        },
        Some(_) => return Err(invalid_import("conflict 必须是 skip、overwrite 或 rename")),
    };
    let section_array = |key: &str| -> Result<&[Value], AppError> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(&[]),
            Some(Value::Array(items)) => Ok(items.as_slice()),
            Some(_) => Err(invalid_import(format!("{key} 必须是数组"))),
        }
    };
    let ssh_items = section_array("ssh_hosts")?;
    let cli_items = section_array("cli_tools")?;
    let mcp_items = section_array("mcp_servers")?;
    let claude_items: Vec<Value> = match obj.get("mcpServers") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => claude_mcp_servers(value)?,
    };
    let has_any_section = obj.contains_key("ssh_hosts")
        || obj.contains_key("cli_tools")
        || obj.contains_key("mcp_servers")
        || obj.contains_key("mcpServers");
    if !has_any_section {
        return Err(invalid_import(
            "缺少导入内容（ssh_hosts、cli_tools、mcp_servers 或 mcpServers）",
        ));
    }

    let mut layer = state.tools.layer();
    let mut hosts = state.tools.ssh_hosts();
    let mut hosts_summary = SectionSummary::default();
    let mut cli_summary = SectionSummary::default();
    let mut mcp_summary = SectionSummary::default();
    let mut changed_mcp_ids: Vec<String> = Vec::new();

    // ---- ssh_hosts ----
    for (index, item) in ssh_items.iter().enumerate() {
        let id_hint = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let (id, config) = match parse_import_ssh_host(item) {
            Ok(value) => value,
            Err(message) => {
                hosts_summary.push_error(index, id_hint, message);
                continue;
            }
        };
        if hosts.hosts.contains_key(&id) {
            match conflict {
                Conflict::Skip => hosts_summary.skipped += 1,
                Conflict::Overwrite => {
                    let mut config = config;
                    if let Some(existing) = hosts.hosts.get(&id) {
                        preserve_ssh_secrets(&mut config, existing);
                    }
                    hosts.hosts.insert(id, config);
                    hosts_summary.updated += 1;
                }
                Conflict::Rename => {
                    match rename_candidate(&id, |candidate| hosts.hosts.contains_key(candidate)) {
                        Some(new_id) => {
                            hosts.hosts.insert(new_id.clone(), config);
                            hosts_summary.created += 1;
                            hosts_summary.renamed.push(new_id);
                        }
                        None => {
                            hosts_summary.push_error(index, Some(&id), "无法生成不冲突的重命名 ID")
                        }
                    }
                }
            }
        } else {
            hosts.hosts.insert(id, config);
            hosts_summary.created += 1;
        }
    }

    // ---- cli_tools ----
    for (index, item) in cli_items.iter().enumerate() {
        let name_hint = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let (name, config) = match parse_import_cli(item) {
            Ok(value) => value,
            Err(message) => {
                cli_summary.push_error(index, name_hint, message);
                continue;
            }
        };
        if config.scope == ToolScope::Remote {
            let Some(host) = config.ssh_host.as_deref() else {
                cli_summary.push_error(index, Some(&name), "远程工具缺少 ssh_host");
                continue;
            };
            if !hosts.hosts.contains_key(host) {
                cli_summary.push_error(
                    index,
                    Some(&name),
                    format!("引用的 SSH 主机不存在：{host}"),
                );
                continue;
            }
        }
        if layer.cli_tools.contains_key(&name) {
            match conflict {
                Conflict::Skip => cli_summary.skipped += 1,
                Conflict::Overwrite => {
                    layer.cli_tools.insert(name, config);
                    cli_summary.updated += 1;
                }
                Conflict::Rename => {
                    let exists = |candidate: &str| {
                        layer.cli_tools.contains_key(candidate)
                            || is_builtin_tool_name(candidate)
                            || state.tools.find_by_name(candidate).is_some()
                    };
                    match rename_candidate(&name, exists) {
                        Some(new_name) => {
                            layer.cli_tools.insert(new_name.clone(), config);
                            cli_summary.created += 1;
                            cli_summary.renamed.push(new_name);
                        }
                        None => {
                            cli_summary.push_error(index, Some(&name), "无法生成不冲突的重命名 ID")
                        }
                    }
                }
            }
        } else {
            layer.cli_tools.insert(name, config);
            cli_summary.created += 1;
        }
    }

    // ---- mcp_servers (+ Claude Desktop mcpServers) ----
    let all_mcp_items: Vec<&Value> = mcp_items.iter().chain(claude_items.iter()).collect();
    for (index, item) in all_mcp_items.iter().enumerate() {
        let id_hint = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let (id, config) = match parse_import_mcp(item) {
            Ok(value) => value,
            Err(message) => {
                mcp_summary.push_error(index, id_hint, message);
                continue;
            }
        };
        if config.transport == McpTransport::SshStdio {
            let Some(host) = config.ssh_host.as_deref() else {
                mcp_summary.push_error(index, Some(&id), "ssh_stdio MCP server 缺少 ssh_host");
                continue;
            };
            if !hosts.hosts.contains_key(host) {
                mcp_summary.push_error(index, Some(&id), format!("引用的 SSH 主机不存在：{host}"));
                continue;
            }
        }
        if layer.mcp_servers.contains_key(&id) {
            match conflict {
                Conflict::Skip => mcp_summary.skipped += 1,
                Conflict::Overwrite => {
                    let mut config = config;
                    if let Some(existing) = layer.mcp_servers.get(&id) {
                        preserve_mcp_secret_map(&mut config.env, &existing.env);
                        preserve_mcp_secret_map(&mut config.headers, &existing.headers);
                    }
                    layer.mcp_servers.insert(id.clone(), config);
                    mcp_summary.updated += 1;
                    changed_mcp_ids.push(id);
                }
                Conflict::Rename => {
                    match rename_candidate(&id, |candidate| {
                        layer.mcp_servers.contains_key(candidate)
                    }) {
                        Some(new_id) => {
                            layer.mcp_servers.insert(new_id.clone(), config);
                            mcp_summary.created += 1;
                            mcp_summary.renamed.push(new_id.clone());
                            changed_mcp_ids.push(new_id);
                        }
                        None => {
                            mcp_summary.push_error(index, Some(&id), "无法生成不冲突的重命名 ID")
                        }
                    }
                }
            }
        } else {
            layer.mcp_servers.insert(id.clone(), config);
            mcp_summary.created += 1;
            changed_mcp_ids.push(id);
        }
    }

    let hosts_changed = hosts_summary.created + hosts_summary.updated > 0;
    let tools_changed =
        cli_summary.created + cli_summary.updated + mcp_summary.created + mcp_summary.updated > 0;
    let mut warnings: Vec<String> = Vec::new();
    if !dry_run {
        if hosts_changed {
            state.tools.save_hosts(hosts).map_err(write_failed)?;
        }
        if tools_changed {
            let discover_ids: Vec<String> = {
                let mut seen = BTreeSet::new();
                changed_mcp_ids
                    .into_iter()
                    .filter(|id| seen.insert(id.clone()))
                    .collect()
            };
            let enabled_ids: Vec<String> = discover_ids
                .into_iter()
                .filter(|id| {
                    layer
                        .mcp_servers
                        .get(id)
                        .is_some_and(|server| server.enabled)
                })
                .collect();
            state.tools.save_layer(layer).map_err(write_failed)?;
            for id in enabled_ids {
                if let Err(error) = state.tools.discover_server(&id, None).await {
                    warnings.push(format!("MCP server {id} 发现失败：{error}"));
                }
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "dry_run": dry_run,
        "summary": {
            "ssh_hosts": hosts_summary.to_json(),
            "cli_tools": cli_summary.to_json(),
            "mcp_servers": mcp_summary.to_json(),
        },
        "warnings": warnings,
    }))
    .into_response())
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn guide_base_url_uses_valid_host_and_safe_scheme() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("127.0.0.1:8787"));
        assert_eq!(guide_base_url(&headers), "http://127.0.0.1:8787");

        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(guide_base_url(&headers), "https://127.0.0.1:8787");

        headers.insert("x-forwarded-proto", HeaderValue::from_static("gopher"));
        assert_eq!(guide_base_url(&headers), "http://127.0.0.1:8787");

        headers.insert(HOST, HeaderValue::from_static("[::1]:9000"));
        assert_eq!(guide_base_url(&headers), "http://[::1]:9000");

        headers.insert(HOST, HeaderValue::from_static("example.com"));
        assert_eq!(guide_base_url(&headers), "http://example.com");
    }

    #[test]
    fn guide_base_url_falls_back_on_missing_or_invalid_host() {
        assert_eq!(guide_base_url(&HeaderMap::new()), DEFAULT_GUIDE_BASE_URL);

        for bad in [
            "evil.example.com/path",
            "user@example.com",
            "bad host",
            "127.0.0.1:8787?x=1",
            "127.0.0.1:8787#frag",
            "host_with_underscore",
            "",
        ] {
            let mut headers = HeaderMap::new();
            if !bad.is_empty() {
                headers.insert(HOST, HeaderValue::from_str(bad).expect("header value"));
            }
            assert_eq!(
                guide_base_url(&headers),
                DEFAULT_GUIDE_BASE_URL,
                "host {bad:?} must fall back"
            );
        }
    }
}
