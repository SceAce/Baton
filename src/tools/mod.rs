//! Tools layer (ToolsManager): the single registry for executable tools.
//!
//! The Workflow model never talks to handlers or external modules directly.
//! It selects one of the tools registered here; the same registry drives:
//! - the task/tool list in the Workflow system prompt (`prompt_catalog`);
//! - strict plan validation (`resolve_tool`, `validate_input`);
//! - Executor pre-flight validation and dispatch metadata;
//! - availability reporting for the HTTP API and WebUI (`status_views`).
//!
//! Three kinds of tools are registered:
//! - nine built-in tools (can be disabled);
//! - user-defined CLI security tools (`tools.toml [cli_tools.<name>]`), local
//!   or remote over SSH;
//! - MCP tools discovered from configured MCP servers
//!   (`tools.toml [mcp_servers.<id>]`).
//!
//! The manager owns the loaded tool/SSH configuration and a shared
//! `Arc<RwLock<..>>` catalog so API updates are immediately visible to the
//! planner, validator and executor without restarting.

pub mod mcp;
pub mod ssh;
pub mod store;

use crate::config::AppConfig;
use crate::llm::Role;
use crate::tools::mcp::McpToolInfo;
use crate::tools::store::{
    escape_shell_arg, is_valid_tool_id, load_ssh_hosts_at, load_tool_layer_at, save_ssh_hosts_at,
    save_tool_layer_at, ssh_hosts_config_path, tools_config_path, validate_cli_config,
    CliToolConfig, McpServerConfig, McpTransport, SshHostsConfig, ToolLayerConfig, ToolScope,
};
use crate::types::{PlannerMode, TaskKind, TaskSpec, ToolView};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

pub use store::{
    CLI_ARGS_MAX_CHARS, CLI_DESCRIPTION_MAX_CHARS, CLI_PATH_MAX_CHARS, CLI_PROMPT_USAGE_MAX_CHARS,
    CLI_TIMEOUT_DEFAULT_SECS, CLI_TIMEOUT_MAX_SECS, CLI_TIMEOUT_MIN_SECS, CLI_TITLE_MAX_CHARS,
    MCP_TIMEOUT_DEFAULT_SECS, MCP_TIMEOUT_MAX_SECS, MCP_TIMEOUT_MIN_SECS, TOOL_ID_MAX_LEN,
};

pub const CUSTOM_TOOL_NAME_MAX_LEN: usize = TOOL_ID_MAX_LEN;
pub const CUSTOM_TOOL_TITLE_MAX_CHARS: usize = CLI_TITLE_MAX_CHARS;
pub const CUSTOM_TOOL_DESCRIPTION_MAX_CHARS: usize = CLI_DESCRIPTION_MAX_CHARS;
pub const CUSTOM_TOOL_COMMAND_MAX_CHARS: usize = CLI_ARGS_MAX_CHARS;
pub const CUSTOM_TOOL_PROMPT_USAGE_MAX_CHARS: usize = CLI_PROMPT_USAGE_MAX_CHARS;

/// Built-in tool names in registration order.
pub const BUILTIN_TOOL_NAMES: [&str; 9] = [
    "text_analysis",
    "inspect",
    "shell",
    "search",
    "fingerprint",
    "dialogue",
    "model_probe",
    "remote_probe",
    "read_evidence",
];

/// Whether a tool runs only locally or may call a configured external service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolNetwork {
    Local,
    External,
}

impl ToolNetwork {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::External => "external",
        }
    }
}

/// Where a tool definition came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSource {
    Builtin,
    Cli,
    Mcp,
}

impl ToolSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Cli => "cli",
            Self::Mcp => "mcp",
        }
    }
}

#[derive(Clone, Debug)]
pub struct McpToolBinding {
    pub server_id: String,
    pub tool_name: String,
    pub transport: McpTransport,
}

/// Snapshot description of one registered tool.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub kind: TaskKind,
    pub name: String,
    pub title: String,
    pub description: String,
    /// Text inserted into the Workflow prompt after `- <name>: `.
    pub prompt_usage: String,
    pub input_schema: Value,
    pub requires_materials: bool,
    pub network: ToolNetwork,
    pub side_effects: Vec<String>,
    pub default_timeout_secs: Option<u64>,
    pub source: ToolSource,
    pub scope: ToolScope,
    pub enabled: bool,
    /// Display form of a CLI command template (`<path> <args_template>`).
    pub command_template: Option<String>,
    pub timeout_secs: Option<u64>,
    /// Required input fields derived from CLI arguments template placeholders.
    pub fields: Vec<String>,
    /// Full CLI definition (for source == Cli).
    pub cli: Option<CliToolConfig>,
    /// MCP binding (for source == Mcp).
    pub mcp: Option<McpToolBinding>,
}

/// Discovery state for one MCP server.
#[derive(Clone, Debug)]
pub struct McpDiscoveryState {
    pub status: String,
    pub error: Option<String>,
    pub tools: Vec<McpToolInfo>,
}

impl Default for McpDiscoveryState {
    fn default() -> Self {
        Self {
            status: "unknown".to_string(),
            error: None,
            tools: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct McpRefreshResult {
    pub id: String,
    pub status: String,
    pub tool_count: usize,
    pub error: Option<String>,
}

/// Availability of the configurable built-in tools for one routing pass.
/// CLI/MCP availability is derived from the live tool registry itself.
#[derive(Clone, Copy, Debug)]
pub struct ToolAvailability {
    pub search: bool,
    pub dialogue: bool,
    pub fingerprint: bool,
    pub probe: bool,
}

impl Default for ToolAvailability {
    fn default() -> Self {
        Self {
            search: true,
            dialogue: true,
            fingerprint: true,
            probe: true,
        }
    }
}

fn probe_available(config: &AppConfig) -> bool {
    config.probe.enabled
        && !matches!(config.workflow.mode, PlannerMode::Mock)
        && !config.mock_override
        && config.roles.get(Role::Exploration).is_some()
}

impl ToolAvailability {
    /// Derive availability from the effective application configuration.
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            search: config.search.is_configured(),
            dialogue: config.dialogue.is_configured(),
            fingerprint: config.fingerprint.is_configured(),
            probe: probe_available(config),
        }
    }
}

/// Per-round context used to rank custom tools in the Workflow routing table.
#[derive(Clone, Debug, Default)]
pub struct ToolRouteContext {
    /// Bounded text describing the problem target, reports and messages.
    pub query: String,
    pub has_materials: bool,
}

/// One rendered tool entry in the routing table.
#[derive(Clone, Debug)]
pub struct ToolRouteEntry {
    pub spec: ToolSpec,
    pub available: bool,
    pub reason: Option<String>,
    pub relevance: f64,
}

/// The Workflow prompt tool section: available tools only, with built-ins
/// pinned and custom tools ranked/truncated by relevance.
#[derive(Clone, Debug)]
pub struct ToolRouteTable {
    pub entries: Vec<ToolRouteEntry>,
    pub unavailable: Vec<(String, String)>,
    pub omitted_custom: usize,
    pub omitted_unavailable: usize,
}

/// Maximum number of ranked CLI/MCP tools included in the prompt. Built-in
/// tools are always listed (when enabled and available) regardless of this cap.
pub const ROUTE_TABLE_MAX_CUSTOM_TOOLS: usize = 12;
/// Per-tool prompt_usage bound inside the routing table.
const ROUTE_TABLE_PROMPT_USAGE_MAX_CHARS: usize = 280;
/// Total custom-tool section character budget.
const ROUTE_TABLE_CUSTOM_SECTION_MAX_CHARS: usize = 3_600;

#[derive(Clone, Debug)]
struct ToolCatalog {
    specs: Vec<ToolSpec>,
    layer: ToolLayerConfig,
    hosts: SshHostsConfig,
    mcp_states: BTreeMap<String, McpDiscoveryState>,
    tools_path: PathBuf,
    ssh_hosts_path: PathBuf,
}

/// Dynamic tool registry. Cheap to clone; clones share the same underlying
/// catalog so updates are visible to every holder (planner, executor, API).
#[derive(Clone, Debug)]
pub struct ToolManager {
    inner: Arc<RwLock<ToolCatalog>>,
}

impl ToolManager {
    fn from_catalog(catalog: ToolCatalog) -> Self {
        Self {
            inner: Arc::new(RwLock::new(catalog)),
        }
    }

    pub fn new() -> Self {
        let layer = ToolLayerConfig::default();
        let hosts = SshHostsConfig::default();
        let states = initial_mcp_states(&layer);
        Self::from_catalog(ToolCatalog {
            specs: build_specs(&layer, &states),
            layer,
            hosts,
            mcp_states: states,
            tools_path: PathBuf::from("tools.toml"),
            ssh_hosts_path: PathBuf::from("ssh_hosts.toml"),
        })
    }

    /// Built-in registry with all six tools enabled.
    pub fn builtin() -> Self {
        Self::new()
    }

    /// Build the registry from files derived from the effective configuration.
    pub fn from_config(config: &AppConfig) -> Self {
        let tools_path = tools_config_path(config);
        let ssh_hosts_path = ssh_hosts_config_path(config);
        let layer = load_tool_layer_at(&tools_path);
        let hosts = load_ssh_hosts_at(&ssh_hosts_path);
        let states = initial_mcp_states(&layer);
        Self::from_catalog(ToolCatalog {
            specs: build_specs(&layer, &states),
            layer,
            hosts,
            mcp_states: states,
            tools_path,
            ssh_hosts_path,
        })
    }

    /// Build an in-memory registry from explicit layer/host definitions (tests
    /// and programmatic callers). No file is read or written.
    pub fn from_layer(layer: ToolLayerConfig, hosts: SshHostsConfig) -> Self {
        let states = initial_mcp_states(&layer);
        Self::from_catalog(ToolCatalog {
            specs: build_specs(&layer, &states),
            layer,
            hosts,
            mcp_states: states,
            tools_path: PathBuf::from("tools.toml"),
            ssh_hosts_path: PathBuf::from("ssh_hosts.toml"),
        })
    }

    /// Reload the tool/host files derived from `config` (used for explicit
    /// reconfiguration/tests). In-memory MCP discovery states for servers that
    /// still exist are preserved.
    pub fn reconfigure(&self, config: &AppConfig) {
        let tools_path = tools_config_path(config);
        let ssh_hosts_path = ssh_hosts_config_path(config);
        let layer = load_tool_layer_at(&tools_path);
        let hosts = load_ssh_hosts_at(&ssh_hosts_path);
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let mut states = initial_mcp_states(&layer);
        for (id, state) in &guard.mcp_states {
            if layer.mcp_servers.contains_key(id) {
                states.insert(id.clone(), state.clone());
            }
        }
        guard.specs = build_specs(&layer, &states);
        guard.layer = layer;
        guard.hosts = hosts;
        guard.mcp_states = states;
        guard.tools_path = tools_path;
        guard.ssh_hosts_path = ssh_hosts_path;
    }

    pub fn layer(&self) -> ToolLayerConfig {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .layer
            .clone()
    }

    pub fn ssh_hosts(&self) -> SshHostsConfig {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .hosts
            .clone()
    }

    pub fn paths(&self) -> (PathBuf, PathBuf) {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        (guard.tools_path.clone(), guard.ssh_hosts_path.clone())
    }

    pub fn mcp_state(&self, server_id: &str) -> Option<McpDiscoveryState> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .mcp_states
            .get(server_id)
            .cloned()
    }

    /// Persist `layer` atomically (0600) and install it in the live catalog.
    pub fn save_layer(&self, layer: ToolLayerConfig) -> Result<(), String> {
        let tools_path = self.paths().0;
        save_tool_layer_at(&tools_path, &layer)?;
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.layer = layer;
        let server_ids: BTreeSet<String> = guard.layer.mcp_servers.keys().cloned().collect();
        guard.mcp_states.retain(|id, _| server_ids.contains(id));
        for id in server_ids {
            guard.mcp_states.entry(id).or_default();
        }
        guard.specs = build_specs(&guard.layer, &guard.mcp_states);
        Ok(())
    }

    /// Persist `hosts` atomically (0600) and install it in the live catalog.
    pub fn save_hosts(&self, hosts: SshHostsConfig) -> Result<(), String> {
        let ssh_hosts_path = self.paths().1;
        save_ssh_hosts_at(&ssh_hosts_path, &hosts)?;
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.hosts = hosts;
        guard.specs = build_specs(&guard.layer, &guard.mcp_states);
        Ok(())
    }

    /// Install a new MCP discovery result and rebuild specs.
    pub fn apply_mcp_discovery(
        &self,
        server_id: &str,
        result: Result<Vec<McpToolInfo>, String>,
    ) -> Result<Vec<McpToolInfo>, String> {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if !guard.layer.mcp_servers.contains_key(server_id) {
            return Err(format!("未找到 MCP server：{server_id}"));
        }
        let outcome = match result {
            Ok(tools) => {
                let filtered = filter_mcp_tools(server_id, tools);
                guard.mcp_states.insert(
                    server_id.to_string(),
                    McpDiscoveryState {
                        status: "ok".to_string(),
                        error: None,
                        tools: filtered.clone(),
                    },
                );
                Ok(filtered)
            }
            Err(error) => {
                guard.mcp_states.insert(
                    server_id.to_string(),
                    McpDiscoveryState {
                        status: "error".to_string(),
                        error: Some(error.clone()),
                        tools: Vec::new(),
                    },
                );
                Err(error)
            }
        };
        guard.specs = build_specs(&guard.layer, &guard.mcp_states);
        outcome
    }

    pub fn mark_mcp_unknown(&self, server_id: &str) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if guard.layer.mcp_servers.contains_key(server_id) {
            guard
                .mcp_states
                .insert(server_id.to_string(), McpDiscoveryState::default());
            guard.specs = build_specs(&guard.layer, &guard.mcp_states);
        }
    }

    /// Discover tools for one MCP server (updates status cache + specs).
    pub async fn discover_server(
        &self,
        server_id: &str,
        timeout_cap: Option<Duration>,
    ) -> Result<Vec<McpToolInfo>, String> {
        let (server, hosts) = {
            let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
            let Some(server) = guard.layer.mcp_servers.get(server_id).cloned() else {
                return Err(format!("未找到 MCP server：{server_id}"));
            };
            (server, guard.hosts.clone())
        };
        let mut timeout = Duration::from_secs(server.timeout_secs.clamp(1, 120));
        if let Some(cap) = timeout_cap {
            timeout = timeout.min(cap.max(Duration::from_secs(1)));
        }
        let result = mcp::discover_tools(&server, &hosts, timeout).await;
        self.apply_mcp_discovery(server_id, result.map_err(|error| error.message()))
    }

    /// Re-discover every enabled MCP server.
    pub async fn refresh_all_mcp(&self, timeout_cap: Option<Duration>) -> Vec<McpRefreshResult> {
        let ids: Vec<String> = {
            let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
            guard
                .layer
                .mcp_servers
                .iter()
                .filter(|(_, server)| server.enabled)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let futures = ids.into_iter().map(|id| async move {
            let result = self.discover_server(&id, timeout_cap).await;
            match result {
                Ok(tools) => McpRefreshResult {
                    id,
                    status: "ok".to_string(),
                    tool_count: tools.len(),
                    error: None,
                },
                Err(error) => McpRefreshResult {
                    id,
                    status: "error".to_string(),
                    tool_count: 0,
                    error: Some(error),
                },
            }
        });
        futures_util::future::join_all(futures).await
    }

    /// Owned snapshot of every registered tool (including disabled ones).
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .specs
            .clone()
    }

    /// Owned snapshot of enabled tools only.
    pub fn enabled_specs(&self) -> Vec<ToolSpec> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .specs
            .iter()
            .filter(|spec| spec.enabled)
            .cloned()
            .collect()
    }

    /// Find any registered tool by name (enabled or disabled).
    pub fn find_by_name(&self, name: &str) -> Option<ToolSpec> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .specs
            .iter()
            .find(|spec| spec.name == trimmed)
            .cloned()
    }

    /// Resolve a tool name for planning/execution. Unknown or disabled tools
    /// are rejected with stable messages (`未知任务种类` / `工具已禁用`).
    pub fn resolve_tool(&self, name: &str) -> Result<ToolSpec, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("缺少工具名称".to_string());
        }
        let Some(spec) = self.find_by_name(trimmed) else {
            return Err("未知任务种类".to_string());
        };
        if !spec.enabled {
            return Err(format!("工具已禁用：{}", spec.name));
        }
        Ok(spec)
    }

    /// Built-in tool spec for a built-in task kind. CLI/MCP tools are looked
    /// up by name instead.
    pub fn get(&self, kind: TaskKind) -> Option<ToolSpec> {
        if kind == TaskKind::Custom {
            return None;
        }
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .specs
            .iter()
            .find(|spec| spec.kind == kind && spec.source == ToolSource::Builtin)
            .cloned()
    }

    pub fn spec_for(&self, kind: TaskKind) -> ToolSpec {
        self.get(kind)
            .expect("all built-in TaskKind variants must be registered in ToolManager")
    }

    pub fn kind_from_name(&self, name: &str) -> Option<TaskKind> {
        self.find_by_name(name)
            .filter(|spec| spec.enabled)
            .map(|spec| spec.kind)
    }

    /// Render the task/tool section injected into the Workflow prompt.
    /// Disabled tools are excluded.
    pub fn prompt_catalog(&self) -> String {
        let mut out = String::new();
        for spec in self.enabled_specs() {
            out.push_str("- ");
            out.push_str(&spec.name);
            out.push_str(": ");
            out.push_str(&spec.prompt_usage);
            out.push('\n');
        }
        out
    }

    /// Build the per-round routing table used by the Workflow prompt:
    /// availability-aware, built-ins pinned, custom CLI/MCP tools ranked by
    /// relevance to `context.query` and capped by count/character budget.
    pub fn route_table(
        &self,
        availability: &ToolAvailability,
        context: &ToolRouteContext,
    ) -> ToolRouteTable {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<ToolRouteEntry> = Vec::new();
        let mut custom: Vec<ToolRouteEntry> = Vec::new();
        let mut unavailable: Vec<(String, String)> = Vec::new();
        let mut omitted_unavailable = 0usize;

        for spec in &guard.specs {
            if !spec.enabled {
                continue;
            }
            let (available, reason) = route_spec_availability(
                spec,
                availability,
                &guard.layer,
                &guard.hosts,
                &guard.mcp_states,
            );
            if !available {
                if unavailable.len() < 8 {
                    unavailable.push((
                        spec.name.clone(),
                        reason.unwrap_or_else(|| "当前不可用".to_string()),
                    ));
                } else {
                    omitted_unavailable += 1;
                }
                continue;
            }
            let relevance = if spec.source == ToolSource::Builtin {
                0.0
            } else {
                route_relevance(spec, &context.query, context.has_materials)
            };
            let entry = ToolRouteEntry {
                spec: spec.clone(),
                available,
                reason,
                relevance,
            };
            if spec.source == ToolSource::Builtin {
                entries.push(entry);
            } else {
                custom.push(entry);
            }
        }

        custom.sort_by(|left, right| {
            right
                .relevance
                .partial_cmp(&left.relevance)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.spec.name.cmp(&right.spec.name))
        });

        let mut omitted_custom = 0usize;
        let mut custom_chars = 0usize;
        let mut included_custom = 0usize;
        for entry in custom {
            if included_custom >= ROUTE_TABLE_MAX_CUSTOM_TOOLS {
                omitted_custom += 1;
                continue;
            }
            let line_chars = render_tool_route_line(&entry.spec).chars().count();
            if custom_chars + line_chars > ROUTE_TABLE_CUSTOM_SECTION_MAX_CHARS
                && included_custom > 0
            {
                omitted_custom += 1;
                continue;
            }
            custom_chars += line_chars;
            included_custom += 1;
            entries.push(entry);
        }

        ToolRouteTable {
            entries,
            unavailable,
            omitted_custom,
            omitted_unavailable,
        }
    }

    /// Check a resolved tool spec against runtime availability. Returns the
    /// same human-readable reasons used by the routing table.
    pub fn check_tool_available(
        &self,
        spec: &ToolSpec,
        availability: &ToolAvailability,
    ) -> Result<(), String> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let (available, reason) = route_spec_availability(
            spec,
            availability,
            &guard.layer,
            &guard.hosts,
            &guard.mcp_states,
        );
        if available {
            Ok(())
        } else {
            Err(reason.unwrap_or_else(|| "当前不可用".to_string()))
        }
    }

    /// Validate a tool's `input` object before planning/execution.
    pub fn validate_input(&self, kind: TaskKind, input: &Value) -> Result<(), String> {
        if kind == TaskKind::Custom {
            return self.validate_custom_input_from_input(input);
        }
        if !input.is_object() {
            return Err("input 必须是 JSON 对象".to_string());
        }
        let obj = input.as_object().expect("checked object");
        match kind {
            TaskKind::TextAnalysis => {
                match obj.get("mode") {
                    Some(Value::String(raw)) => {
                        let mode = raw.trim();
                        if !matches!(mode, "lines" | "token_frequencies" | "distinct") {
                            return Err(format!(
                                "不支持的文本分析模式：{mode}（支持 lines、token_frequencies、distinct）"
                            ));
                        }
                    }
                    Some(Value::Null) | None => {
                        return Err(
                            "缺少分析模式：input.mode 必须为 lines、token_frequencies 或 distinct"
                                .to_string(),
                        )
                    }
                    Some(_) => {
                        return Err(
                            "input.mode 必须是字符串（lines、token_frequencies 或 distinct）"
                                .to_string(),
                        )
                    }
                }
                validate_optional_nonempty_string(obj, "material_id")?;
                validate_optional_nonempty_string(obj, "filename")?;
            }
            TaskKind::Inspect => {
                if let Some(value) = obj.get("material_ids") {
                    match value {
                        Value::Null => {}
                        Value::Array(items) => {
                            for (idx, item) in items.iter().enumerate() {
                                match item.as_str().map(str::trim) {
                                    Some(text) if !text.is_empty() => {}
                                    Some(_) => {
                                        return Err(format!(
                                            "input.material_ids 第 {} 项必须是非空字符串",
                                            idx + 1
                                        ))
                                    }
                                    None => {
                                        return Err(format!(
                                            "input.material_ids 第 {} 项必须是非空字符串",
                                            idx + 1
                                        ))
                                    }
                                }
                            }
                        }
                        _ => return Err("input.material_ids 必须是字符串数组".to_string()),
                    }
                }
            }
            TaskKind::Shell => {
                let command = match obj.get("command") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Null) | None => {
                        return Err("缺少命令：input.command 必须是非空字符串".to_string())
                    }
                    Some(_) => return Err("input.command 必须是非空字符串".to_string()),
                };
                if command.trim().is_empty() {
                    return Err("命令为空：input.command 不能为空或仅包含空白".to_string());
                }
                let chars = command.chars().count();
                if chars > 8000 {
                    return Err(format!("命令过长：最多允许 8000 个字符，实际 {chars} 个"));
                }
                match obj.get("timeout_secs") {
                    None | Some(Value::Null) => {}
                    Some(Value::Number(number)) => {
                        if let Some(value) = number.as_i64() {
                            if value < 0 {
                                return Err("input.timeout_secs 不能为负数".to_string());
                            }
                        } else if number.as_u64().is_none() {
                            if let Some(value) = number.as_f64() {
                                if !value.is_finite() || value < 0.0 {
                                    return Err("input.timeout_secs 不能为负数".to_string());
                                }
                            } else {
                                return Err("input.timeout_secs 必须是非负整数".to_string());
                            }
                        }
                    }
                    Some(_) => return Err("input.timeout_secs 必须是非负整数".to_string()),
                }
            }
            TaskKind::Search => {
                if let Some(value) = obj.get("query") {
                    match value {
                        Value::Null | Value::String(_) => {}
                        _ => return Err("input.query 必须是字符串".to_string()),
                    }
                }
            }
            TaskKind::Fingerprint => {
                validate_optional_nonempty_string(obj, "material_id")?;
                validate_optional_nonempty_string(obj, "filename")?;
                validate_optional_nonempty_string(obj, "query")?;
            }
            TaskKind::Dialogue => {
                if let Some(value) = obj.get("question") {
                    match value {
                        Value::Null | Value::String(_) => {}
                        _ => return Err("input.question 必须是字符串".to_string()),
                    }
                }
            }
            TaskKind::ModelProbe => {
                validate_optional_nonempty_string(obj, "material_id")?;
                validate_optional_nonempty_string(obj, "filename")?;
                validate_optional_nonempty_string(obj, "focus")?;
            }
            TaskKind::RemoteProbe => {
                let target = match obj.get("target") {
                    Some(Value::String(raw)) if !raw.trim().is_empty() => raw.trim(),
                    Some(Value::String(_)) => {
                        return Err("缺少目标：input.target 不能为空字符串".to_string())
                    }
                    Some(Value::Null) | None => {
                        return Err("缺少目标：input.target 必须是非空字符串".to_string())
                    }
                    Some(_) => return Err("input.target 必须是非空字符串".to_string()),
                };
                if target.chars().count() > 2048 {
                    return Err("input.target 不能超过 2048 个字符".to_string());
                }
                if let Some(value) = obj.get("mode") {
                    match value {
                        Value::Null => {}
                        Value::String(raw) if matches!(raw.trim(), "http" | "banner") => {}
                        _ => return Err("input.mode 必须是 http 或 banner".to_string()),
                    }
                }
                if let Some(value) = obj.get("method") {
                    match value {
                        Value::Null => {}
                        Value::String(raw) if matches!(raw.trim(), "GET" | "HEAD") => {}
                        _ => return Err("input.method 必须是 GET 或 HEAD".to_string()),
                    }
                }
                validate_optional_nonempty_string(obj, "path")?;
                validate_optional_nonempty_string(obj, "focus")?;
                if let Some(value) = obj.get("analyze") {
                    match value {
                        Value::Null | Value::Bool(_) => {}
                        _ => return Err("input.analyze 必须是布尔值".to_string()),
                    }
                }
            }
            TaskKind::ReadEvidence => {
                let kind = match obj.get("kind") {
                    Some(Value::String(raw)) => raw.trim(),
                    _ => return Err(
                        "缺少 kind：input.kind 必须是 report/task_log/snapshot_file/task_ledger"
                            .to_string(),
                    ),
                };
                if !matches!(
                    kind,
                    "report" | "task_log" | "snapshot_file" | "task_ledger"
                ) {
                    return Err(
                        "input.kind 必须是 report、task_log、snapshot_file 或 task_ledger"
                            .to_string(),
                    );
                }
                if kind != "task_ledger" {
                    validate_optional_nonempty_string(obj, "id")?;
                    let has_id = obj
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|value| !value.is_empty());
                    if !has_id {
                        return Err("缺少 id：该 kind 需要提供 input.id".to_string());
                    }
                }
                if kind == "snapshot_file" {
                    let path = obj
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| "snapshot_file 需要提供 input.path".to_string())?;
                    if path.starts_with('/') || path.contains("..") {
                        return Err("input.path 必须是快照内相对路径且不能包含 ..".to_string());
                    }
                }
                if let Some(value) = obj.get("max_chars") {
                    match value {
                        Value::Null => {}
                        Value::Number(number) => {
                            let Some(max) = number.as_u64() else {
                                return Err(
                                    "input.max_chars 必须是 200 到 20000 的整数".to_string()
                                );
                            };
                            if !(200..=20000).contains(&max) {
                                return Err("input.max_chars 必须在 200 到 20000 之间".to_string());
                            }
                        }
                        _ => return Err("input.max_chars 必须是 200 到 20000 的整数".to_string()),
                    }
                }
            }
            TaskKind::Custom => unreachable!("handled above"),
        }
        Ok(())
    }

    fn validate_custom_input_from_input(&self, input: &Value) -> Result<(), String> {
        let obj = input
            .as_object()
            .ok_or_else(|| "input 必须是 JSON 对象".to_string())?;
        let name = match obj.get("_tool") {
            Some(Value::String(raw)) if !raw.trim().is_empty() => raw.trim(),
            Some(Value::String(_)) => return Err("input._tool 不能为空字符串".to_string()),
            Some(Value::Null) | None => {
                return Err("缺少工具名称：input._tool 必须是非空字符串".to_string())
            }
            Some(_) => return Err("input._tool 必须是非空字符串".to_string()),
        };
        let spec = self.resolve_tool(name)?;
        if spec.kind != TaskKind::Custom {
            return Err(format!("工具 {} 不是自定义工具", spec.name));
        }
        validate_custom_tool_input(&spec, input)
    }

    /// Validate input against a concrete ToolSpec (built-in, CLI or MCP).
    pub fn validate_tool_input(&self, spec: &ToolSpec, input: &Value) -> Result<(), String> {
        if spec.kind == TaskKind::Custom {
            validate_custom_tool_input(spec, input)
        } else {
            self.validate_input(spec.kind, input)
        }
    }

    /// Validate input by registered tool name; resolves enabled tools only.
    pub fn validate_named_input(&self, name: &str, input: &Value) -> Result<(), String> {
        let spec = self.resolve_tool(name)?;
        self.validate_tool_input(&spec, input)
    }

    pub fn validate_task_spec(&self, task: &TaskSpec) -> Result<(), String> {
        self.validate_input(task.kind, &task.input)
    }

    /// Render a CLI tool's command (shell-quoted path + rendered args template).
    pub fn render_command(&self, spec: &ToolSpec, input: &Value) -> Result<String, String> {
        let Some(cfg) = spec.cli.as_ref() else {
            return Err(format!("工具 {} 不支持自定义命令模板", spec.name));
        };
        if spec.source != ToolSource::Cli {
            return Err(format!("工具 {} 不支持自定义命令模板", spec.name));
        }
        if !spec.enabled {
            return Err(format!("工具已禁用：{}", spec.name));
        }
        validate_custom_tool_input(spec, input)?;
        let rendered_args = render_command_template(&cfg.args_template, input)?;
        let path = escape_shell_arg(cfg.path.trim());
        if rendered_args.trim().is_empty() {
            Ok(path)
        } else {
            Ok(format!("{path} {rendered_args}"))
        }
    }

    /// Availability/tool views for the HTTP API and UI.
    pub fn status_views(&self, config: &AppConfig) -> Vec<ToolView> {
        let (specs, layer, hosts, states) = {
            let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
            (
                guard.specs.clone(),
                guard.layer.clone(),
                guard.hosts.clone(),
                guard.mcp_states.clone(),
            )
        };
        specs
            .into_iter()
            .map(|spec| build_tool_view(&spec, config, &layer, &hosts, &states))
            .collect()
    }
}

impl Default for ToolManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRouteTable {
    /// Render the routing table into the Workflow system prompt section.
    pub fn render_prompt(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&render_tool_route_line(&entry.spec));
            out.push('\n');
        }
        if !self.unavailable.is_empty() {
            let listed: Vec<String> = self
                .unavailable
                .iter()
                .map(|(name, reason)| format!("{name}（{reason}）"))
                .collect();
            let more = if self.omitted_unavailable > 0 {
                format!("，另有 {} 个", self.omitted_unavailable)
            } else {
                String::new()
            };
            out.push_str(&format!(
                "- 当前不可用工具（未配置；如确需诊断可派发一次，执行报告会说明故障原因，不要重复派发）：{}{more}\n",
                listed.join("、")
            ));
        }
        if self.omitted_custom > 0 {
            out.push_str(&format!(
                "- 另有 {} 个工具未在本轮路由表列出（可通过 /api/tools 查看完整目录）\n",
                self.omitted_custom
            ));
        }
        out
    }
}

fn route_clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn route_required_fields(schema: &Value) -> Vec<String> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|field| !field.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn render_tool_route_line(spec: &ToolSpec) -> String {
    let usage = route_clip(spec.prompt_usage.trim(), ROUTE_TABLE_PROMPT_USAGE_MAX_CHARS);
    let mut hints: Vec<String> = Vec::new();
    let required = route_required_fields(&spec.input_schema);
    if !required.is_empty() {
        hints.push(format!("必填:{}", required.join(",")));
    }
    if spec.requires_materials {
        hints.push("需材料".to_string());
    } else {
        hints.push("无需材料".to_string());
    }
    if spec.network == ToolNetwork::External {
        hints.push("外部网络".to_string());
    }
    if spec.scope == ToolScope::Remote {
        hints.push("远程主机".to_string());
    }
    if let Some(timeout) = spec.timeout_secs.filter(|value| *value > 0) {
        hints.push(format!("超时{timeout}s"));
    }
    if hints.is_empty() {
        format!("- {}: {usage}", spec.name)
    } else {
        format!("- {}: {usage} [{}]", spec.name, hints.join(" | "))
    }
}

fn route_spec_availability(
    spec: &ToolSpec,
    availability: &ToolAvailability,
    layer: &ToolLayerConfig,
    hosts: &SshHostsConfig,
    states: &BTreeMap<String, McpDiscoveryState>,
) -> (bool, Option<String>) {
    if !spec.enabled {
        return (false, Some("工具已禁用".to_string()));
    }
    match spec.source {
        ToolSource::Builtin => match spec.kind {
            TaskKind::Search => (
                availability.search,
                (!availability.search)
                    .then(|| "搜索服务未配置（检查 search.provider/base_url/api_key）".to_string()),
            ),
            TaskKind::Dialogue => (
                availability.dialogue,
                (!availability.dialogue)
                    .then(|| "对话服务未配置（检查 dialogue 角色或 BATON_DIALOGUE_*）".to_string()),
            ),
            TaskKind::Fingerprint => (
                availability.fingerprint,
                (!availability.fingerprint)
                    .then(|| "指纹服务未配置（检查 fingerprint.mode 与模型/索引配置）".to_string()),
            ),
            TaskKind::ModelProbe => (
                availability.probe,
                (!availability.probe).then(|| {
                    "模型 Probe 未启用（检查 [probe] enabled 与 exploration 角色配置）".to_string()
                }),
            ),
            TaskKind::RemoteProbe => (true, None),
            _ => (true, None),
        },
        ToolSource::Cli => match spec
            .cli
            .as_ref()
            .map(|cfg| cfg.scope)
            .unwrap_or(ToolScope::Local)
        {
            ToolScope::Local => (true, None),
            ToolScope::Remote => {
                let host_id = spec
                    .cli
                    .as_ref()
                    .and_then(|cfg| cfg.ssh_host.as_deref())
                    .unwrap_or("");
                match hosts.hosts.get(host_id) {
                    Some(host) if host.enabled => (true, None),
                    Some(_) => (false, Some(format!("SSH 主机已禁用：{host_id}"))),
                    None => (false, Some(format!("SSH 主机不存在：{host_id}"))),
                }
            }
        },
        ToolSource::Mcp => {
            let server_id = spec
                .mcp
                .as_ref()
                .map(|binding| binding.server_id.as_str())
                .unwrap_or("");
            let server_enabled = layer
                .mcp_servers
                .get(server_id)
                .is_some_and(|server| server.enabled);
            if !server_enabled {
                (false, Some(format!("MCP server 已禁用：{server_id}")))
            } else {
                match states.get(server_id) {
                    Some(state) if state.status == "ok" => (true, None),
                    Some(state) if state.status == "error" => (
                        false,
                        Some(
                            state
                                .error
                                .clone()
                                .unwrap_or_else(|| "MCP server 发现失败".to_string()),
                        ),
                    ),
                    _ => (false, Some("MCP server 尚未发现".to_string())),
                }
            }
        }
    }
}

const ROUTE_SYNONYM_GROUPS: &[&[&str]] = &[
    &[
        "reverse",
        "逆向",
        "ida",
        "ghidra",
        "gdb",
        "objdump",
        "disassemble",
        "反编译",
    ],
    &[
        "crypto", "密码", "rsa", "aes", "cipher", "加密", "解密", "hash",
    ],
    &["web", "网络", "http", "https", "sql", "xss", "url", "接口"],
    &[
        "misc",
        "隐写",
        "stego",
        "forensics",
        "取证",
        "图片",
        "压缩包",
    ],
    &["pwn", "溢出", "rop", "heap", "栈", "二进制", "elf"],
    &["search", "搜索", "writeup", "公开", "资料"],
    &["fingerprint", "指纹", "匹配", "知识库", "候选"],
    &["shell", "命令", "执行", "terminal", "bash"],
    &["dialogue", "对话", "建议", "推理", "咨询"],
];

fn is_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

fn tokenize_route_text(text: &str) -> BTreeSet<String> {
    const STOP_WORDS: &[&str] = &[
        "the", "and", "for", "with", "from", "this", "that", "to", "of", "in", "on", "is", "are",
        "be", "or", "as", "by", "it", "at", "an", "we", "you", "task", "input",
    ];
    let mut tokens = BTreeSet::new();
    let mut ascii = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |ascii: &mut String, tokens: &mut BTreeSet<String>| {
        if ascii.len() >= 2 && !STOP_WORDS.contains(&ascii.as_str()) {
            tokens.insert(ascii.clone());
        }
        ascii.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, tokens: &mut BTreeSet<String>| {
        if run.len() == 2 || run.len() == 3 || run.len() == 4 {
            tokens.insert(run.iter().collect::<String>());
        }
        for pair in run.windows(2) {
            tokens.insert(pair.iter().collect::<String>());
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut tokens);
            ascii.push(ch.to_ascii_lowercase());
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk_run, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk_run, &mut tokens);
    tokens
}

fn expand_route_tokens(tokens: BTreeSet<String>) -> BTreeSet<String> {
    let mut expanded = tokens.clone();
    for token in &tokens {
        for group in ROUTE_SYNONYM_GROUPS {
            if group.iter().any(|word| *word == token) {
                for word in *group {
                    expanded.insert((*word).to_string());
                }
            }
        }
    }
    expanded
}

fn route_doc_tokens(spec: &ToolSpec) -> Vec<(String, f64)> {
    let tags = spec
        .cli
        .as_ref()
        .map(|cfg| cfg.tags.join(" "))
        .unwrap_or_default();
    let mut weights: BTreeMap<String, f64> = BTreeMap::new();
    let mut add_field = |text: &str, weight: f64| {
        for token in tokenize_route_text(text) {
            weights
                .entry(token)
                .and_modify(|current| *current = current.max(weight))
                .or_insert(weight);
        }
    };
    add_field(&spec.name, 2.0);
    add_field(&tags, 1.5);
    add_field(&spec.title, 1.2);
    add_field(&spec.description, 1.0);
    add_field(&spec.prompt_usage, 0.8);
    add_field(&spec.fields.join(" "), 0.5);
    weights.into_iter().collect()
}

fn route_relevance(spec: &ToolSpec, query: &str, has_materials: bool) -> f64 {
    if query.trim().is_empty() {
        return 0.0;
    }
    let query_tokens = expand_route_tokens(tokenize_route_text(query));
    if query_tokens.is_empty() {
        return 0.0;
    }
    let mut score = 0.0f64;
    for (token, weight) in route_doc_tokens(spec) {
        if query_tokens.contains(&token) {
            score += weight;
        }
    }
    if spec.requires_materials && !has_materials {
        score *= 0.85;
    }
    (score * 1000.0).round() / 1000.0
}

fn initial_mcp_states(layer: &ToolLayerConfig) -> BTreeMap<String, McpDiscoveryState> {
    layer
        .mcp_servers
        .keys()
        .map(|id| (id.clone(), McpDiscoveryState::default()))
        .collect()
}

fn build_tool_view(
    spec: &ToolSpec,
    config: &AppConfig,
    layer: &ToolLayerConfig,
    hosts: &SshHostsConfig,
    states: &BTreeMap<String, McpDiscoveryState>,
) -> ToolView {
    let (available, reason) = if !spec.enabled {
        let reason = match spec.source {
            ToolSource::Builtin => "工具已禁用".to_string(),
            ToolSource::Cli => "工具已禁用".to_string(),
            ToolSource::Mcp => {
                if layer.settings.disabled_mcp_tools.contains(&spec.name) {
                    "工具已禁用".to_string()
                } else if spec
                    .mcp
                    .as_ref()
                    .and_then(|binding| layer.mcp_servers.get(&binding.server_id))
                    .is_some_and(|server| !server.enabled)
                {
                    "MCP server 已禁用".to_string()
                } else {
                    "工具已禁用".to_string()
                }
            }
        };
        (false, Some(reason))
    } else {
        match spec.source {
            ToolSource::Builtin => match spec.kind {
                TaskKind::Search => (
                    config.search.is_configured(),
                    (!config.search.is_configured()).then(|| {
                        "搜索服务未配置（检查 search.provider/base_url/api_key）".to_string()
                    }),
                ),
                TaskKind::Dialogue => (
                    config.dialogue.is_configured(),
                    (!config.dialogue.is_configured()).then(|| {
                        "对话服务未配置（检查 dialogue 角色或 BATON_DIALOGUE_*）".to_string()
                    }),
                ),
                TaskKind::Fingerprint => (
                    config.fingerprint.is_configured(),
                    (!config.fingerprint.is_configured()).then(|| {
                        "指纹服务未配置（检查 fingerprint.mode 与模型/索引配置）".to_string()
                    }),
                ),
                TaskKind::ModelProbe => (
                    probe_available(config),
                    (!probe_available(config)).then(|| {
                        "模型 Probe 未启用（检查 [probe] enabled 与 exploration 角色配置）"
                            .to_string()
                    }),
                ),
                TaskKind::RemoteProbe => (true, None),
                _ => (true, None),
            },
            ToolSource::Cli => {
                if let Some(cfg) = &spec.cli {
                    match cfg.scope {
                        ToolScope::Local => (true, None),
                        ToolScope::Remote => {
                            let host_id = cfg.ssh_host.as_deref().unwrap_or("");
                            match hosts.hosts.get(host_id) {
                                Some(host) if host.enabled => (true, None),
                                Some(_) => (false, Some(format!("SSH 主机已禁用：{host_id}"))),
                                None => (false, Some(format!("SSH 主机不存在：{host_id}"))),
                            }
                        }
                    }
                } else {
                    (true, None)
                }
            }
            ToolSource::Mcp => {
                let server_id = spec
                    .mcp
                    .as_ref()
                    .map(|b| b.server_id.as_str())
                    .unwrap_or("");
                let server_enabled = layer
                    .mcp_servers
                    .get(server_id)
                    .is_some_and(|server| server.enabled);
                if !server_enabled {
                    (false, Some(format!("MCP server 已禁用：{server_id}")))
                } else {
                    match states.get(server_id) {
                        Some(state) if state.status == "ok" => (true, None),
                        Some(state) if state.status == "error" => (
                            false,
                            Some(
                                state
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "MCP server 发现失败".to_string()),
                            ),
                        ),
                        _ => (false, Some("MCP server 尚未发现".to_string())),
                    }
                }
            }
        }
    };

    let cli = spec.cli.as_ref();
    let scope = cli.map(|cfg| cfg.scope).unwrap_or(spec.scope);
    let cli_path = cli.map(|cfg| cfg.path.clone());
    let args_template = cli.map(|cfg| cfg.args_template.clone());
    let ssh_host = cli.and_then(|cfg| cfg.ssh_host.clone());
    let use_sudo = cli.map(|cfg| cfg.use_sudo).unwrap_or(false);
    let tags = cli.map(|cfg| cfg.tags.clone()).unwrap_or_default();
    let mcp_server = spec.mcp.as_ref().map(|b| b.server_id.clone());
    let mcp_tool_name = spec.mcp.as_ref().map(|b| b.tool_name.clone());
    ToolView {
        name: spec.name.clone(),
        title: spec.title.clone(),
        description: spec.description.clone(),
        prompt_usage: spec.prompt_usage.clone(),
        input_schema: spec.input_schema.clone(),
        requires_materials: spec.requires_materials,
        network: spec.network.as_str().to_string(),
        side_effects: spec.side_effects.clone(),
        available,
        reason,
        enabled: spec.enabled,
        source: spec.source.as_str().to_string(),
        scope: scope.as_str().to_string(),
        tool_network: spec.network.as_str().to_string(),
        path: cli_path,
        args_template,
        ssh_host,
        use_sudo,
        mcp_server,
        mcp_tool_name,
        tags,
        can_edit: spec.source == ToolSource::Cli,
        can_delete: spec.source == ToolSource::Cli,
        command_template: spec.command_template.clone(),
        timeout_secs: spec.timeout_secs,
    }
}

fn validate_optional_nonempty_string(obj: &Map<String, Value>, key: &str) -> Result<(), String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(raw)) => {
            if raw.trim().is_empty() {
                Err(format!("input.{key} 不能为空字符串"))
            } else {
                Ok(())
            }
        }
        Some(_) => Err(format!("input.{key} 必须是非空字符串")),
    }
}

// ---------------------------------------------------------------------------
// Template parsing and validation
// ---------------------------------------------------------------------------

/// Whether `name` is one of the built-in tool names.
pub fn is_builtin_tool_name(name: &str) -> bool {
    BUILTIN_TOOL_NAMES.contains(&name)
}

pub fn is_valid_custom_tool_name(name: &str) -> bool {
    is_valid_tool_id(name)
}

fn is_valid_placeholder_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Validate a CLI tool name (format, length, built-in/prefix collision).
pub fn validate_custom_tool_name(name: &str) -> Result<(), String> {
    store::validate_cli_tool_name(name)
}

/// Parse `{field}` placeholders in a command template, returning unique field
/// names in first-appearance order.
pub fn parse_command_template(template: &str) -> Result<Vec<String>, String> {
    let mut fields: Vec<String> = Vec::new();
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let mut inner = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    match next {
                        '}' => {
                            closed = true;
                            break;
                        }
                        '{' => return Err("命令模板不支持嵌套花括号".to_string()),
                        other => inner.push(other),
                    }
                }
                if !closed {
                    return Err("命令模板包含未闭合的花括号".to_string());
                }
                if inner.is_empty() {
                    return Err("命令模板包含空占位符 {}".to_string());
                }
                if !is_valid_placeholder_name(&inner) {
                    return Err(format!(
                        "命令模板占位符非法：{{{inner}}}（字段名需匹配 [A-Za-z_][A-Za-z0-9_]*）"
                    ));
                }
                if inner == "_tool" {
                    return Err("命令模板占位符不能使用保留字段名 _tool".to_string());
                }
                if !fields.iter().any(|field| field == &inner) {
                    fields.push(inner);
                }
            }
            '}' => return Err("命令模板包含未配对的右花括号".to_string()),
            _ => {}
        }
    }
    Ok(fields)
}

/// Generate the default prompt usage from placeholder fields + description.
pub fn auto_prompt_usage(fields: &[String], description: &str) -> String {
    let mut obj = String::from("{");
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            obj.push(',');
        }
        obj.push('"');
        obj.push_str(field);
        obj.push_str("\":\"...\"");
    }
    obj.push('}');
    format!("{obj}；{}", description.trim())
}

/// Generate prompt usage for an MCP tool from its input schema properties.
pub fn auto_prompt_usage_from_schema(schema: &Value, description: &str) -> String {
    let fields: Vec<String> = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();
    auto_prompt_usage(&fields, description)
}

/// Build the JSON input schema for a CLI tool's required placeholder fields.
pub fn build_custom_tool_input_schema(fields: &[String]) -> Value {
    let mut properties = Map::new();
    for field in fields {
        properties.insert(
            field.clone(),
            json!({
                "type": "string",
                "minLength": 1,
                "description": format!("必填参数 {field}")
            }),
        );
    }
    json!({
        "type": "object",
        "required": fields,
        "properties": Value::Object(properties)
    })
}

/// Strictly validate a normalized CLI tool definition.
pub fn validate_custom_tool_definition(name: &str, cfg: &CliToolConfig) -> Result<(), String> {
    validate_cli_config(name, cfg)
}

fn display_command_template(path: &str, args_template: &str) -> String {
    let path = path.trim();
    let args = args_template.trim();
    if args.is_empty() {
        path.to_string()
    } else {
        format!("{path} {args}")
    }
}

fn compile_cli_spec(name: &str, cfg: &CliToolConfig) -> Result<ToolSpec, String> {
    validate_cli_config(name, cfg)?;
    let fields = parse_command_template(&cfg.args_template)?;
    let title = cfg.title.trim().to_string();
    let description = cfg.description.trim().to_string();
    let prompt_usage = cfg
        .prompt_usage
        .as_deref()
        .map(str::trim)
        .filter(|usage| !usage.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| auto_prompt_usage(&fields, &description));
    let input_schema = build_custom_tool_input_schema(&fields);
    let network = match cfg.scope {
        ToolScope::Local => ToolNetwork::Local,
        ToolScope::Remote => ToolNetwork::External,
    };
    let side_effects = match cfg.scope {
        ToolScope::Local => vec!["在尝试工作区副本中执行本地 CLI 工具（非 OS 级沙箱）".to_string()],
        ToolScope::Remote => vec![format!(
            "通过 SSH 在远程主机 {} 上执行命令（非 OS 级沙箱）",
            cfg.ssh_host.as_deref().unwrap_or("")
        )],
    };
    Ok(ToolSpec {
        kind: TaskKind::Custom,
        name: name.to_string(),
        title,
        description,
        prompt_usage,
        input_schema,
        requires_materials: cfg.requires_materials,
        network,
        side_effects,
        default_timeout_secs: Some(cfg.timeout_secs),
        source: ToolSource::Cli,
        scope: cfg.scope,
        enabled: cfg.enabled,
        command_template: Some(display_command_template(&cfg.path, &cfg.args_template)),
        timeout_secs: Some(cfg.timeout_secs),
        fields,
        cli: Some(cfg.clone()),
        mcp: None,
    })
}

fn is_valid_mcp_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

pub fn mcp_tool_id(server_id: &str, tool_name: &str) -> String {
    format!("mcp__{server_id}__{tool_name}")
}

fn filter_mcp_tools(server_id: &str, tools: Vec<McpToolInfo>) -> Vec<McpToolInfo> {
    let mut out = Vec::new();
    for tool in tools {
        let composite = mcp_tool_id(server_id, &tool.name);
        if !is_valid_mcp_tool_name(&tool.name) || composite.len() > 128 {
            tracing::warn!(
                server = %server_id,
                tool = %tool.name,
                "跳过非法或过长的 MCP 工具名"
            );
            continue;
        }
        out.push(tool);
    }
    out
}

fn compile_mcp_specs(
    server_id: &str,
    server: &McpServerConfig,
    state: Option<&McpDiscoveryState>,
    disabled_mcp_tools: &BTreeSet<&str>,
) -> Vec<ToolSpec> {
    let Some(state) = state else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    for tool in &state.tools {
        let name = mcp_tool_id(server_id, &tool.name);
        if !is_valid_mcp_tool_name(&tool.name) || name.len() > 128 {
            continue;
        }
        let server_title = if server.title.trim().is_empty() {
            server_id
        } else {
            server.title.trim()
        };
        let title = format!("{server_title} / {}", tool.name);
        let description = if tool.description.trim().is_empty() {
            tool.name.clone()
        } else {
            tool.description.trim().to_string()
        };
        let input_schema = if tool.input_schema.is_object() {
            tool.input_schema.clone()
        } else {
            json!({"type": "object", "properties": {}})
        };
        let prompt_usage = auto_prompt_usage_from_schema(&input_schema, &description);
        let (scope, network, side_effects) = match server.transport {
            McpTransport::Stdio => (
                ToolScope::Local,
                ToolNetwork::Local,
                vec!["启动本地 MCP stdio server 进程（非 OS 级沙箱）".to_string()],
            ),
            McpTransport::Http | McpTransport::Sse => (
                ToolScope::Remote,
                ToolNetwork::External,
                vec![format!(
                    "向已配置的 MCP 服务（{}）发送 JSON-RPC 请求",
                    server.transport.as_str()
                )],
            ),
            McpTransport::SshStdio => (
                ToolScope::Remote,
                ToolNetwork::External,
                vec![format!(
                    "通过 SSH 主机 {} 启动远程 MCP stdio server",
                    server.ssh_host.as_deref().unwrap_or("")
                )],
            ),
        };
        let enabled = server.enabled && !disabled_mcp_tools.contains(name.as_str());
        specs.push(ToolSpec {
            kind: TaskKind::Custom,
            name: name.clone(),
            title,
            description,
            prompt_usage,
            input_schema,
            requires_materials: false,
            network,
            side_effects,
            default_timeout_secs: Some(server.timeout_secs),
            source: ToolSource::Mcp,
            scope,
            enabled,
            command_template: None,
            timeout_secs: Some(server.timeout_secs),
            fields: Vec::new(),
            cli: None,
            mcp: Some(McpToolBinding {
                server_id: server_id.to_string(),
                tool_name: tool.name.clone(),
                transport: server.transport,
            }),
        });
    }
    specs
}

fn build_specs(
    layer: &ToolLayerConfig,
    states: &BTreeMap<String, McpDiscoveryState>,
) -> Vec<ToolSpec> {
    let disabled: BTreeSet<&str> = layer
        .settings
        .disabled_builtins
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .collect();
    let disabled_mcp: BTreeSet<&str> = layer
        .settings
        .disabled_mcp_tools
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .collect();
    let mut specs = builtin_specs();
    for spec in &mut specs {
        if disabled.contains(spec.name.as_str()) {
            spec.enabled = false;
        }
    }
    for (name, cfg) in &layer.cli_tools {
        match compile_cli_spec(name, cfg) {
            Ok(spec) => specs.push(spec),
            Err(error) => {
                tracing::warn!(tool = %name, error = %error, "跳过非法 CLI 工具定义");
            }
        }
    }
    for (server_id, server) in &layer.mcp_servers {
        specs.extend(compile_mcp_specs(
            server_id,
            server,
            states.get(server_id),
            &disabled_mcp,
        ));
    }
    specs
}

/// Validate an input object against a CLI tool's fixed placeholder fields:
/// required non-empty string fields, no unknown fields, and `_tool` matches.
pub fn validate_custom_tool_input(spec: &ToolSpec, input: &Value) -> Result<(), String> {
    let obj = input
        .as_object()
        .ok_or_else(|| "input 必须是 JSON 对象".to_string())?;
    if let Some(value) = obj.get("_tool") {
        match value {
            Value::String(raw) if raw.trim() == spec.name => {}
            Value::String(_) => {
                return Err(format!("input._tool 必须与工具名称一致：{}", spec.name))
            }
            _ => return Err("input._tool 必须是非空字符串".to_string()),
        }
    }
    if spec.source == ToolSource::Mcp {
        let mut filtered = obj.clone();
        filtered.remove("_tool");
        return validate_mcp_schema_value("input", &Value::Object(filtered), &spec.input_schema);
    }
    for key in obj.keys() {
        if key == "_tool" {
            continue;
        }
        if !spec.fields.iter().any(|field| field == key) {
            return Err(format!("input 包含未知字段：{key}"));
        }
    }
    for field in &spec.fields {
        match obj.get(field) {
            Some(Value::String(raw)) if !raw.trim().is_empty() => {}
            Some(Value::String(_)) => return Err(format!("input.{field} 不能为空字符串")),
            Some(Value::Null) | None => return Err(format!("缺少必填字段：input.{field}")),
            Some(_) => return Err(format!("input.{field} 必须是非空字符串")),
        }
    }
    Ok(())
}

fn json_type_matches(value: &Value, expected: &str) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        _ => true,
    }
}

fn validate_mcp_schema_value(path: &str, value: &Value, schema: &Value) -> Result<(), String> {
    match schema {
        Value::Bool(true) | Value::Null => return Ok(()),
        Value::Bool(false) => return Err(format!("{path} 不允许提供")),
        Value::Object(obj) => {
            if let Some(expected) = obj.get("type") {
                let types: Vec<&str> = match expected {
                    Value::String(text) => vec![text.as_str()],
                    Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                    _ => Vec::new(),
                };
                if !types.is_empty() && !types.iter().any(|t| json_type_matches(value, t)) {
                    return Err(format!("{path} 类型错误：应为 {}", types.join("|")));
                }
            }
            if let Some(Value::Array(options)) = obj.get("enum") {
                if !options.iter().any(|option| option == value) {
                    return Err(format!("{path} 不在允许的枚举值中"));
                }
            }
            if let Some(Value::Array(required)) = obj.get("required") {
                if let Some(map) = value.as_object() {
                    for key in required.iter().filter_map(Value::as_str) {
                        if !map.contains_key(key) {
                            return Err(format!("缺少必填字段：{path}.{key}"));
                        }
                    }
                }
            }
            if let Some(text) = value.as_str() {
                let chars = text.chars().count() as u64;
                if let Some(min) = obj.get("minLength").and_then(Value::as_u64) {
                    if chars < min {
                        return Err(format!("{path} 长度不足：至少 {min} 个字符"));
                    }
                }
                if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
                    if chars > max {
                        return Err(format!("{path} 过长：最多 {max} 个字符"));
                    }
                }
                if let Some(pattern) = obj.get("pattern").and_then(Value::as_str) {
                    if let Ok(regex) = regex::Regex::new(pattern) {
                        if !regex.is_match(text) {
                            return Err(format!("{path} 格式不符合要求"));
                        }
                    }
                }
            }
            if let Some(number) = value.as_f64() {
                if let Some(min) = obj.get("minimum").and_then(Value::as_f64) {
                    if number < min {
                        return Err(format!("{path} 小于最小值 {min}"));
                    }
                }
                if let Some(max) = obj.get("maximum").and_then(Value::as_f64) {
                    if number > max {
                        return Err(format!("{path} 大于最大值 {max}"));
                    }
                }
            }
            if let Some(items) = value.as_array() {
                if let Some(min) = obj.get("minItems").and_then(Value::as_u64) {
                    if (items.len() as u64) < min {
                        return Err(format!("{path} 至少需要 {min} 项"));
                    }
                }
                if let Some(max) = obj.get("maxItems").and_then(Value::as_u64) {
                    if (items.len() as u64) > max {
                        return Err(format!("{path} 最多允许 {max} 项"));
                    }
                }
                if let Some(item_schema) = obj.get("items") {
                    for (idx, item) in items.iter().enumerate() {
                        validate_mcp_schema_value(&format!("{path}[{idx}]"), item, item_schema)?;
                    }
                }
            }
            if let Some(map) = value.as_object() {
                let properties = obj.get("properties").and_then(Value::as_object);
                for (key, item_value) in map {
                    if let Some(prop_schema) = properties.and_then(|p| p.get(key)) {
                        validate_mcp_schema_value(
                            &format!("{path}.{key}"),
                            item_value,
                            prop_schema,
                        )?;
                    } else {
                        match obj.get("additionalProperties") {
                            Some(Value::Bool(false)) => {
                                return Err(format!("{path} 包含未知字段：{key}"));
                            }
                            Some(additional @ Value::Object(_)) => {
                                validate_mcp_schema_value(
                                    &format!("{path}.{key}"),
                                    item_value,
                                    additional,
                                )?;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Render a validated command template, replacing each `{field}` with its
/// shell-escaped input value.
pub fn render_command_template(template: &str, input: &Value) -> Result<String, String> {
    let obj = input
        .as_object()
        .ok_or_else(|| "input 必须是 JSON 对象".to_string())?;
    let mut out = String::new();
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let mut inner = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    match next {
                        '}' => {
                            closed = true;
                            break;
                        }
                        '{' => return Err("命令模板不支持嵌套花括号".to_string()),
                        other => inner.push(other),
                    }
                }
                if !closed {
                    return Err("命令模板包含未闭合的花括号".to_string());
                }
                if inner.is_empty() {
                    return Err("命令模板包含空占位符 {}".to_string());
                }
                if !is_valid_placeholder_name(&inner) {
                    return Err(format!("命令模板占位符非法：{{{inner}}}"));
                }
                if inner == "_tool" {
                    return Err("命令模板占位符不能使用保留字段名 _tool".to_string());
                }
                let value = match obj.get(&inner) {
                    Some(Value::String(raw)) if !raw.trim().is_empty() => raw,
                    Some(Value::String(_)) => return Err(format!("input.{inner} 不能为空字符串")),
                    Some(Value::Null) | None => return Err(format!("缺少必填字段：input.{inner}")),
                    Some(_) => return Err(format!("input.{inner} 必须是非空字符串")),
                };
                out.push_str(&escape_shell_arg(value));
            }
            '}' => return Err("命令模板包含未配对的右花括号".to_string()),
            other => out.push(other),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Built-in tool definitions
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn builtin_tool(
    kind: TaskKind,
    name: &str,
    title: &str,
    description: &str,
    prompt_usage: &str,
    input_schema: Value,
    requires_materials: bool,
    network: ToolNetwork,
    side_effects: Vec<String>,
    timeout_secs: Option<u64>,
) -> ToolSpec {
    ToolSpec {
        kind,
        name: name.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        prompt_usage: prompt_usage.to_string(),
        input_schema,
        requires_materials,
        network,
        side_effects,
        default_timeout_secs: timeout_secs,
        source: ToolSource::Builtin,
        scope: ToolScope::Local,
        enabled: true,
        command_template: None,
        timeout_secs,
        fields: Vec::new(),
        cli: None,
        mcp: None,
    }
}

fn builtin_specs() -> Vec<ToolSpec> {
    static BUILTIN: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    BUILTIN
        .get_or_init(|| {
            vec![
                builtin_tool(
                    TaskKind::TextAnalysis,
                    "text_analysis",
                    "文本分析",
                    "统计工作区文本文件的行数、词频或不同内容。",
                    r#"{"mode":"lines"|"token_frequencies"|"distinct","material_id":"可选材料ID","filename":"可选文件名"}；统计文本的行数、词频或不同内容。"#,
                    json!({
                        "type": "object",
                        "required": ["mode"],
                        "properties": {
                            "mode": {
                                "type": "string",
                                "enum": ["lines", "token_frequencies", "distinct"],
                                "description": "分析模式"
                            },
                            "material_id": {"type": "string", "description": "可选材料 ID"},
                            "filename": {"type": "string", "description": "可选文件名"}
                        }
                    }),
                    true,
                    ToolNetwork::Local,
                    vec!["读取工作区内的文本材料副本，不修改原件".to_string()],
                    None,
                ),
                builtin_tool(
                    TaskKind::Inspect,
                    "inspect",
                    "检查分析",
                    "检查附件元数据、结构、可打印字符串与 Probe 结果。",
                    r#"{} 或 {"material_ids":["材料ID"]}；检查附件元数据与结构。"#,
                    json!({
                        "type": "object",
                        "properties": {
                            "material_ids": {
                                "type": "array",
                                "items": {"type": "string"},
                                "description": "可选材料 ID 列表；省略时检查本次尝试使用的全部材料"
                            }
                        }
                    }),
                    true,
                    ToolNetwork::Local,
                    vec!["读取工作区材料副本与只读原件".to_string()],
                    None,
                ),
                builtin_tool(
                    TaskKind::Shell,
                    "shell",
                    "命令执行",
                    "在独立尝试工作区中运行 shell 命令（本地进程，非 OS 沙箱）。",
                    r#"{"command":"...","timeout_secs":可选整数}；在隔离副本中执行命令；工作区根目录已包含题目材料副本，直接使用相对文件名，不要用 find / 全盘搜索宿主。仅用于明确必要的分析命令，不要尝试访问宿主原始文件、其他题目目录或外部凭据。"#,
                    json!({
                        "type": "object",
                        "required": ["command"],
                        "properties": {
                            "command": {"type": "string", "description": "要执行的 shell 命令（UTF-8）"},
                            "timeout_secs": {"type": "number", "minimum": 0, "description": "可选超时秒数（运行时上限 600 秒）"}
                        }
                    }),
                    true,
                    ToolNetwork::Local,
                    vec![
                        "在尝试工作区副本中启动本机 shell 进程".to_string(),
                        "可读写工作区文件并访问本机网络（非 OS 级沙箱）".to_string(),
                    ],
                    Some(600),
                ),
                builtin_tool(
                    TaskKind::Search,
                    "search",
                    "公开搜索",
                    "查询公开搜索服务，返回相关摘要与原始来源链接并合并重复来源。",
                    r#"{"query":"..."}；公开搜索。只提供必要且可公开的查询词，不含私有信息、候选或未授权附件内容。"#,
                    json!({
                        "type": "object",
                        "properties": {
                            "query": {
                                "type": "string",
                                "description": "可公开搜索的查询词；为空时由低成本探索角色或题目目标生成"
                            }
                        }
                    }),
                    false,
                    ToolNetwork::External,
                    vec![
                        "向已配置的公开搜索服务发送脱敏查询".to_string(),
                        "可能按服务约定产生调用费用".to_string(),
                    ],
                    None,
                ),
                builtin_tool(
                    TaskKind::Fingerprint,
                    "fingerprint",
                    "指纹匹配",
                    "使用本地知识库/嵌入模型匹配材料指纹，返回相似知识条目与来源。",
                    r#"{"material_id":"可选材料ID","filename":"可选文件名","query":"可选文本描述"}；本地知识库指纹匹配（query 直接检索文本描述，如技术假设或线索）。"#,
                    json!({
                        "type": "object",
                        "properties": {
                            "material_id": {"type": "string", "description": "可选材料 ID"},
                            "filename": {"type": "string", "description": "可选文件名"},
                            "query": {"type": "string", "minLength": 1, "description": "可选自由文本描述/假设，用于直接检索知识库"}
                        }
                    }),
                    true,
                    ToolNetwork::External,
                    vec![
                        "可能向已配置的嵌入服务发送脱敏后的指纹文本（local 模式不发请求）".to_string(),
                    ],
                    None,
                ),
                builtin_tool(
                    TaskKind::Dialogue,
                    "dialogue",
                    "对话建议",
                    "先整理可分享背景，再向推理模型咨询建议与依据；建议不会自动写入事实。",
                    r#"{"question":"..."}；向对话层咨询建议。建议不是事实，不能直接写入 facts，也不能借此规避任务规则。"#,
                    json!({
                        "type": "object",
                        "properties": {
                            "question": {
                                "type": "string",
                                "description": "可选问题；为空时使用题目目标"
                            }
                        }
                    }),
                    true,
                    ToolNetwork::External,
                    vec![
                        "向已配置的对话模型发送脱敏后的目标、事实、材料元数据与已授权摘录".to_string(),
                    ],
                    None,
                ),
                builtin_tool(
                    TaskKind::ModelProbe,
                    "model_probe",
                    "模型 Probe 分析",
                    "用 Probe 模型只读分析材料元数据/允许分享的摘录，返回摘要、观察与知识检索查询。",
                    r#"{"material_id":"可选材料ID","filename":"可选文件名","focus":"可选关注点"}；让 Probe 模型分析材料，输出只作参考。"#,
                    json!({
                        "type": "object",
                        "properties": {
                            "material_id": {"type": "string", "description": "可选材料 ID"},
                            "filename": {"type": "string", "description": "可选文件名"},
                            "focus": {"type": "string", "description": "可选关注点"}
                        }
                    }),
                    true,
                    ToolNetwork::External,
                    vec![
                        "向已配置的 Probe 模型发送脱敏后的目标、材料元数据与允许分享的摘录".to_string(),
                    ],
                    None,
                ),
                builtin_tool(
                    TaskKind::RemoteProbe,
                    "remote_probe",
                    "远程探测",
                    "对题目提供的远程 HTTP/TCP 目标做有界探测（单目标、单请求），可选用 Probe 模型分析响应。",
                    r#"{"target":"URL 或 host:port","mode":"http|banner","method":"GET|HEAD","path":"/","focus":"可选关注点","analyze":true}；只探测用户明确提供的单一目标，不扫描网段。"#,
                    json!({
                        "type": "object",
                        "required": ["target"],
                        "properties": {
                            "target": {"type": "string", "description": "URL（http/https）或 host:port"},
                            "mode": {"type": "string", "enum": ["http", "banner"], "description": "探测模式，默认 http"},
                            "method": {"type": "string", "enum": ["GET", "HEAD"], "description": "HTTP 方法，默认 GET"},
                            "path": {"type": "string", "description": "HTTP 路径，默认 /"},
                            "focus": {"type": "string", "description": "可选 Probe 模型分析关注点"},
                            "analyze": {"type": "boolean", "description": "是否用 Probe 模型分析响应，默认 true（Probe 启用时）"}
                        }
                    }),
                    false,
                    ToolNetwork::External,
                    vec![
                        "向指定目标发起一次有界 HTTP/TCP 探测（不跟随重定向、不扫描网段）".to_string(),
                        "可能调用 Probe 模型分析脱敏后的响应摘要，产生外部调用费用".to_string(),
                    ],
                    None,
                ),
                builtin_tool(
                    TaskKind::ReadEvidence,
                    "read_evidence",
                    "读取背景证据",
                    "按稳定 ID 只读读取报告、任务日志、快照文件或任务台账，避免重新执行任务获取背景。",
                    r#"{"kind":"report|task_log|snapshot_file|task_ledger","id":"报告/任务/快照ID","path":"快照内文件路径","offset":"可选起始行号（0 起）","max_chars":4000}；只读读取已有背景证据；长日志用 offset 分段读取，不要反复派发 shell 截取。"#,
                    json!({
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": {"type": "string", "enum": ["report", "task_log", "snapshot_file", "task_ledger"]},
                            "id": {"type": "string", "description": "report/task_log 使用 report_id；snapshot_file 使用 snapshot_id"},
                            "path": {"type": "string", "description": "snapshot_file 的快照内相对路径"},
                            "offset": {"type": "number", "minimum": 0, "description": "可选起始行号（0 起），用于分段读取任务日志/快照文本"},
                            "max_chars": {"type": "number", "minimum": 200, "maximum": 20000, "description": "返回文本上限，默认 4000"}
                        }
                    }),
                    false,
                    ToolNetwork::Local,
                    vec!["只读读取本题目已保存的报告、日志、快照文件与任务台账".to_string()],
                    None,
                ),
            ]
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FingerprintMode;
    use crate::tools::store::{SshAuth, SshHostConfig, ToolSettings};

    fn cli_config() -> CliToolConfig {
        CliToolConfig {
            title: "Checksec 检查".to_string(),
            description: "检查 ELF 二进制保护机制".to_string(),
            scope: ToolScope::Local,
            path: "/usr/bin/checksec".to_string(),
            args_template: "--file={filename} --output={format}".to_string(),
            prompt_usage: None,
            timeout_secs: 30,
            requires_materials: true,
            use_sudo: false,
            ssh_host: None,
            enabled: true,
            tags: vec!["binary".to_string(), "pwn".to_string()],
        }
    }

    fn layer_with_cli() -> ToolLayerConfig {
        let mut layer = ToolLayerConfig {
            settings: ToolSettings {
                disabled_builtins: vec!["dialogue".to_string()],
                disabled_mcp_tools: Vec::new(),
            },
            ..ToolLayerConfig::default()
        };
        layer.cli_tools.insert("checksec".to_string(), cli_config());
        layer
    }

    #[test]
    fn builtin_registry_lists_all_six_tools_uniquely() {
        let tools = ToolManager::builtin();
        let specs = tools.specs();
        assert_eq!(specs.len(), 9);
        let mut names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 9);
        for kind in [
            TaskKind::TextAnalysis,
            TaskKind::Inspect,
            TaskKind::Shell,
            TaskKind::Search,
            TaskKind::Fingerprint,
            TaskKind::Dialogue,
            TaskKind::ModelProbe,
            TaskKind::RemoteProbe,
            TaskKind::ReadEvidence,
        ] {
            let spec = tools.spec_for(kind);
            assert_eq!(tools.kind_from_name(&spec.name), Some(kind));
            assert!(!spec.prompt_usage.is_empty());
            assert!(spec.input_schema.get("properties").is_some());
            assert_eq!(spec.source, ToolSource::Builtin);
            assert!(spec.enabled);
        }
    }

    #[test]
    fn prompt_catalog_contains_every_tool() {
        let catalog = ToolManager::builtin().prompt_catalog();
        for name in [
            "text_analysis",
            "inspect",
            "shell",
            "search",
            "fingerprint",
            "dialogue",
        ] {
            assert!(catalog.contains(name), "catalog missing {name}: {catalog}");
        }
    }

    #[test]
    fn validates_text_analysis_and_shell_inputs_with_stable_errors() {
        let tools = ToolManager::builtin();
        assert!(tools
            .validate_input(TaskKind::TextAnalysis, &json!({"mode": "lines"}))
            .is_ok());
        let err = tools
            .validate_input(TaskKind::TextAnalysis, &json!({"mode": "bogus"}))
            .unwrap_err();
        assert!(err.contains("不支持的文本分析模式"));
        let err = tools
            .validate_input(TaskKind::TextAnalysis, &json!({}))
            .unwrap_err();
        assert!(err.contains("缺少分析模式"));
        let err = tools
            .validate_input(TaskKind::Shell, &json!({}))
            .unwrap_err();
        assert!(err.contains("缺少命令"));
        let err = tools
            .validate_input(TaskKind::Shell, &json!({"command": "   "}))
            .unwrap_err();
        assert!(err.contains("命令为空"));
        let err = tools
            .validate_input(
                TaskKind::Shell,
                &json!({"command": "x", "timeout_secs": -1}),
            )
            .unwrap_err();
        assert!(err.contains("不能为负数"));
        let long = "x".repeat(8001);
        let err = tools
            .validate_input(TaskKind::Shell, &json!({"command": long}))
            .unwrap_err();
        assert!(err.contains("命令过长"));
    }

    #[test]
    fn validates_inspect_search_fingerprint_and_dialogue_inputs() {
        let tools = ToolManager::builtin();
        assert!(tools.validate_input(TaskKind::Inspect, &json!({})).is_ok());
        assert!(tools
            .validate_input(TaskKind::Inspect, &json!({"material_ids": ["m1"]}))
            .is_ok());
        assert!(tools
            .validate_input(TaskKind::Inspect, &json!({"material_ids": "m1"}))
            .is_err());
        assert!(tools
            .validate_input(TaskKind::Inspect, &json!({"material_ids": [""]}))
            .is_err());
        assert!(tools.validate_input(TaskKind::Search, &json!({})).is_ok());
        assert!(tools
            .validate_input(TaskKind::Search, &json!({"query": "ctf"}))
            .is_ok());
        assert!(tools
            .validate_input(TaskKind::Search, &json!({"query": 3}))
            .is_err());
        assert!(tools
            .validate_input(TaskKind::Fingerprint, &json!({"material_id": "m1"}))
            .is_ok());
        assert!(tools
            .validate_input(TaskKind::Fingerprint, &json!({"filename": ""}))
            .is_err());
        assert!(tools.validate_input(TaskKind::Dialogue, &json!({})).is_ok());
        assert!(tools
            .validate_input(TaskKind::Dialogue, &json!({"question": "next?"}))
            .is_ok());
        assert!(tools
            .validate_input(TaskKind::Dialogue, &json!({"question": 1}))
            .is_err());
    }

    #[test]
    fn status_views_report_availability_from_config() {
        let mut cfg = AppConfig::default();
        cfg.search.provider = None;
        cfg.dialogue.base_url = None;
        cfg.dialogue.api_key = None;
        cfg.dialogue.small_model = None;
        cfg.dialogue.reasoning_model = None;
        cfg.fingerprint.mode = FingerprintMode::Unconfigured;
        let views = ToolManager::builtin().status_views(&cfg);
        let by_name = |name: &str| views.iter().find(|v| v.name == name).unwrap();
        assert!(by_name("text_analysis").available);
        assert!(by_name("inspect").available);
        assert!(by_name("shell").available);
        assert!(!by_name("search").available);
        assert!(by_name("search").reason.is_some());
        assert!(!by_name("dialogue").available);
        assert!(by_name("dialogue").reason.is_some());
        assert!(!by_name("fingerprint").available);
        assert_eq!(by_name("shell").network, "local");
        assert_eq!(by_name("shell").tool_network, "local");
        assert_eq!(by_name("search").network, "external");
        assert_eq!(by_name("shell").source, "builtin");
        assert_eq!(by_name("shell").scope, "local");
        assert!(by_name("shell").path.is_none());
        assert!(by_name("shell").command_template.is_none());
        assert!(!by_name("shell").can_edit);
        assert!(!by_name("shell").can_delete);
        assert!(by_name("shell").enabled);

        cfg.fingerprint.mode = FingerprintMode::Local;
        let views = ToolManager::builtin().status_views(&cfg);
        assert!(
            views
                .iter()
                .find(|v| v.name == "fingerprint")
                .unwrap()
                .available
        );
    }

    #[test]
    fn template_parsing_derives_fields_and_rejects_malformed_templates() {
        assert_eq!(
            parse_command_template("checksec --file={filename} --output={format}").unwrap(),
            vec!["filename".to_string(), "format".to_string()]
        );
        assert_eq!(
            parse_command_template("echo {a} {a} {b_2}").unwrap(),
            vec!["a".to_string(), "b_2".to_string()]
        );
        assert_eq!(
            parse_command_template("echo hello").unwrap(),
            Vec::<String>::new()
        );
        for bad in [
            "echo {}",
            "echo {",
            "echo }",
            "echo {a{b}}",
            "echo {1bad}",
            "echo {a b}",
            "echo {_tool}",
        ] {
            assert!(
                parse_command_template(bad).is_err(),
                "template should be rejected: {bad}"
            );
        }
    }

    #[test]
    fn from_layer_loads_cli_tools_and_disabled_builtins() {
        let tools = ToolManager::from_layer(layer_with_cli(), SshHostsConfig::default());
        let specs = tools.specs();
        assert_eq!(specs.len(), 10);
        let checksec = tools.find_by_name("checksec").expect("cli tool");
        assert_eq!(checksec.kind, TaskKind::Custom);
        assert_eq!(checksec.source, ToolSource::Cli);
        assert_eq!(checksec.scope, ToolScope::Local);
        assert!(checksec.enabled);
        assert_eq!(checksec.timeout_secs, Some(30));
        assert_eq!(
            checksec.command_template.as_deref(),
            Some("/usr/bin/checksec --file={filename} --output={format}")
        );
        assert_eq!(
            checksec.fields,
            vec!["filename".to_string(), "format".to_string()]
        );
        let schema = &checksec.input_schema;
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"], json!(["filename", "format"]));
        assert_eq!(schema["properties"]["filename"]["type"], "string");
        assert_eq!(schema["properties"]["format"]["type"], "string");
        assert_eq!(
            checksec.prompt_usage,
            "{\"filename\":\"...\",\"format\":\"...\"}；检查 ELF 二进制保护机制"
        );
        let dialogue = tools.spec_for(TaskKind::Dialogue);
        assert!(!dialogue.enabled);
        let catalog = tools.prompt_catalog();
        assert!(catalog.contains("checksec"));
        assert!(!catalog.contains("- dialogue:"));
        assert!(tools
            .resolve_tool("dialogue")
            .unwrap_err()
            .contains("工具已禁用"));
        assert!(tools.resolve_tool("checksec").is_ok());
        assert!(tools
            .resolve_tool("nope")
            .unwrap_err()
            .contains("未知任务种类"));
    }

    #[test]
    fn cli_validation_rules_and_no_args_prompt_usage() {
        let mut layer = ToolLayerConfig::default();
        layer.cli_tools.insert(
            "no_args".to_string(),
            CliToolConfig {
                title: "无参数工具".to_string(),
                description: "只打印信息".to_string(),
                scope: ToolScope::Local,
                path: "/usr/bin/uname".to_string(),
                args_template: "-a".to_string(),
                prompt_usage: None,
                timeout_secs: 60,
                requires_materials: false,
                use_sudo: false,
                ssh_host: None,
                enabled: true,
                tags: Vec::new(),
            },
        );
        let tools = ToolManager::from_layer(layer, SshHostsConfig::default());
        let spec = tools.find_by_name("no_args").unwrap();
        assert_eq!(spec.prompt_usage, "{}；只打印信息");
        assert_eq!(spec.input_schema["required"], json!([]));
        assert!(!spec.requires_materials);

        let bad = CliToolConfig {
            args_template: "echo {".to_string(),
            ..cli_config()
        };
        assert!(validate_custom_tool_definition("bad", &bad).is_err());
        assert!(validate_custom_tool_definition("Bad", &cli_config()).is_err());
        assert!(validate_custom_tool_definition("shell", &cli_config()).is_err());
        assert!(validate_custom_tool_definition("mcp__x", &cli_config()).is_err());
        assert!(validate_custom_tool_definition("", &cli_config()).is_err());
        let mut bad_timeout = cli_config();
        bad_timeout.timeout_secs = 601;
        assert!(validate_custom_tool_definition("checksec", &bad_timeout).is_err());
        let mut remote_without_host = cli_config();
        remote_without_host.scope = ToolScope::Remote;
        assert!(validate_custom_tool_definition("checksec", &remote_without_host).is_err());
        let mut remote_ok = remote_without_host.clone();
        remote_ok.ssh_host = Some("devbox".to_string());
        assert!(validate_custom_tool_definition("checksec", &remote_ok).is_ok());
    }

    #[test]
    fn cli_input_validation_and_command_rendering() {
        let tools = ToolManager::from_layer(layer_with_cli(), SshHostsConfig::default());
        let spec = tools.find_by_name("checksec").unwrap();
        assert!(tools
            .validate_tool_input(
                &spec,
                &json!({"filename": "a b", "format": "json", "_tool": "checksec"})
            )
            .is_ok());
        assert!(tools
            .validate_tool_input(&spec, &json!({"filename": "a"}))
            .unwrap_err()
            .contains("缺少必填字段"));
        assert!(tools
            .validate_tool_input(&spec, &json!({"filename": "  ", "format": "json"}))
            .unwrap_err()
            .contains("不能为空"));
        assert!(tools
            .validate_tool_input(&spec, &json!({"filename": "a", "format": 1}))
            .unwrap_err()
            .contains("非空字符串"));
        assert!(tools
            .validate_tool_input(
                &spec,
                &json!({"filename": "a", "format": "json", "extra": "x"})
            )
            .unwrap_err()
            .contains("未知字段"));
        assert!(tools
            .validate_tool_input(
                &spec,
                &json!({"filename": "a", "format": "json", "_tool": "other"})
            )
            .unwrap_err()
            .contains("_tool"));

        let input = json!({"filename": "a b'c;$(x)", "format": "json", "_tool": "checksec"});
        let rendered = tools.render_command(&spec, &input).unwrap();
        assert_eq!(
            rendered,
            "'/usr/bin/checksec' --file='a b'\\''c;$(x)' --output='json'"
        );
        assert!(tools
            .validate_input(TaskKind::Custom, &json!({"filename": "a"}))
            .is_err());
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "checksec", "filename": "a"})
            )
            .unwrap_err()
            .contains("缺少必填字段"));
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "checksec", "filename": "a", "format": "json"})
            )
            .is_ok());
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "shell", "question": "x"})
            )
            .unwrap_err()
            .contains("不是自定义工具"));
    }

    #[test]
    fn status_views_include_cli_metadata_and_remote_host_availability() {
        let mut layer = layer_with_cli();
        layer.cli_tools.get_mut("checksec").unwrap().enabled = false;
        let mut remote = cli_config();
        remote.title = "远程检查".to_string();
        remote.scope = ToolScope::Remote;
        remote.ssh_host = Some("devbox".to_string());
        layer.cli_tools.insert("remote_check".to_string(), remote);
        let hosts = SshHostsConfig {
            local: store::LocalSudoConfig::default(),
            hosts: BTreeMap::from([(
                "devbox".to_string(),
                SshHostConfig {
                    title: "Devbox".to_string(),
                    host: "192.0.2.10".to_string(),
                    user: "ctf".to_string(),
                    auth: SshAuth::Password,
                    password: Some("secret".to_string()),
                    ..SshHostConfig::default()
                },
            )]),
        };
        let tools = ToolManager::from_layer(layer, hosts);
        let cfg = AppConfig::default();
        let views = tools.status_views(&cfg);
        let by_name = |name: &str| views.iter().find(|v| v.name == name).unwrap().clone();
        let checksec = by_name("checksec");
        assert_eq!(checksec.source, "cli");
        assert_eq!(checksec.scope, "local");
        assert_eq!(checksec.path.as_deref(), Some("/usr/bin/checksec"));
        assert_eq!(
            checksec.args_template.as_deref(),
            Some("--file={filename} --output={format}")
        );
        assert_eq!(checksec.tags, vec!["binary", "pwn"]);
        assert!(checksec.can_edit);
        assert!(checksec.can_delete);
        assert!(!checksec.enabled);
        assert!(!checksec.available);
        assert_eq!(checksec.reason.as_deref(), Some("工具已禁用"));
        assert_eq!(checksec.timeout_secs, Some(30));
        assert_eq!(checksec.network, "local");
        let remote = by_name("remote_check");
        assert_eq!(remote.scope, "remote");
        assert_eq!(remote.ssh_host.as_deref(), Some("devbox"));
        assert_eq!(remote.network, "external");
        assert!(remote.available);
        let dialogue = by_name("dialogue");
        assert_eq!(dialogue.source, "builtin");
        assert!(!dialogue.enabled);
        assert!(!dialogue.available);
        assert_eq!(dialogue.reason.as_deref(), Some("工具已禁用"));
        assert!(!dialogue.can_edit);
        assert!(!dialogue.can_delete);
    }

    #[test]
    fn mcp_schema_validation_and_tool_views() {
        let mut layer = ToolLayerConfig::default();
        let server = McpServerConfig {
            title: "Fake".to_string(),
            description: "fake mcp".to_string(),
            transport: McpTransport::Stdio,
            path: Some("/usr/bin/python3".to_string()),
            enabled: true,
            ..McpServerConfig::default()
        };
        layer.mcp_servers.insert("fake".to_string(), server);
        let tools = ToolManager::from_layer(layer.clone(), SshHostsConfig::default());
        let info = McpToolInfo {
            name: "echo".to_string(),
            title: None,
            description: "回显文本".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["text"],
                "properties": {
                    "text": {"type": "string", "minLength": 1},
                    "count": {"type": "integer", "minimum": 1}
                }
            }),
        };
        assert!(tools.apply_mcp_discovery("fake", Ok(vec![info])).is_ok());
        let spec = tools.find_by_name("mcp__fake__echo").unwrap();
        assert_eq!(spec.source, ToolSource::Mcp);
        assert_eq!(spec.scope, ToolScope::Local);
        assert_eq!(
            spec.prompt_usage,
            "{\"count\":\"...\",\"text\":\"...\"}；回显文本"
        );
        let view = tools
            .status_views(&AppConfig::default())
            .into_iter()
            .find(|v| v.name == "mcp__fake__echo")
            .unwrap();
        assert_eq!(view.source, "mcp");
        assert_eq!(view.scope, "local");
        assert_eq!(view.mcp_server.as_deref(), Some("fake"));
        assert_eq!(view.mcp_tool_name.as_deref(), Some("echo"));
        assert!(view.enabled);
        assert!(view.available);
        assert!(!view.can_edit);
        assert!(!view.can_delete);
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "mcp__fake__echo", "text": "hi"})
            )
            .is_ok());
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "mcp__fake__echo", "text": ""})
            )
            .unwrap_err()
            .contains("长度不足"));
        assert!(tools
            .validate_input(
                TaskKind::Custom,
                &json!({"_tool": "mcp__fake__echo", "text": "hi", "count": 0})
            )
            .unwrap_err()
            .contains("小于最小值"));
        assert!(tools
            .validate_input(TaskKind::Custom, &json!({"_tool": "mcp__fake__echo"}))
            .unwrap_err()
            .contains("缺少必填字段"));

        // Disabled MCP tool via settings.
        layer.settings.disabled_mcp_tools = vec!["mcp__fake__echo".to_string()];
        let tools = ToolManager::from_layer(layer, SshHostsConfig::default());
        let _ = tools.apply_mcp_discovery(
            "fake",
            Ok(vec![McpToolInfo {
                name: "echo".to_string(),
                title: None,
                description: "回显文本".to_string(),
                input_schema: json!({"type": "object"}),
            }]),
        );
        let spec = tools.find_by_name("mcp__fake__echo").unwrap();
        assert!(!spec.enabled);
        assert!(tools.resolve_tool("mcp__fake__echo").is_err());
    }

    #[test]
    fn route_table_hides_unavailable_builtins_and_lists_reasons() {
        let tools = ToolManager::builtin();
        let availability = ToolAvailability {
            search: false,
            dialogue: false,
            fingerprint: false,
            probe: true,
        };
        let context = ToolRouteContext {
            query: "请联网搜索 writeup，并向对话模型咨询建议".to_string(),
            has_materials: false,
        };
        let table = tools.route_table(&availability, &context);
        let names: Vec<&str> = table
            .entries
            .iter()
            .map(|entry| entry.spec.name.as_str())
            .collect();
        assert!(names.contains(&"text_analysis"));
        assert!(names.contains(&"inspect"));
        assert!(names.contains(&"shell"));
        assert!(!names.contains(&"search"));
        assert!(!names.contains(&"dialogue"));
        assert!(!names.contains(&"fingerprint"));
        assert_eq!(table.unavailable.len(), 3);
        let rendered = table.render_prompt();
        assert!(rendered.contains("当前不可用工具"));
        assert!(rendered.contains("搜索服务未配置"));
        assert!(rendered.contains("对话服务未配置"));
        assert!(rendered.contains("指纹服务未配置"));
        // Built-in entries carry required-field and material hints.
        assert!(rendered.contains("必填:mode"));
        assert!(rendered.contains("需材料"));
    }

    #[test]
    fn route_table_ranks_custom_tools_by_relevance_and_caps_count() {
        let mut layer = ToolLayerConfig::default();
        for index in 0..15 {
            let mut cfg = cli_config();
            cfg.title = format!("通用工具 {index}");
            cfg.description = "通用辅助工具，不针对特定题型".to_string();
            cfg.tags = vec!["utility".to_string()];
            layer.cli_tools.insert(format!("tool_{index:02}"), cfg);
        }
        let mut checksec = cli_config();
        checksec.title = "Checksec 逆向分析".to_string();
        checksec.description = "检查 ELF 二进制保护机制".to_string();
        checksec.tags = vec!["binary".to_string(), "pwn".to_string(), "逆向".to_string()];
        layer.cli_tools.insert("checksec".to_string(), checksec);
        let tools = ToolManager::from_layer(layer, SshHostsConfig::default());

        let context = ToolRouteContext {
            query: "逆向分析一个 ELF 二进制，检查保护和漏洞".to_string(),
            has_materials: true,
        };
        let table = tools.route_table(&ToolAvailability::default(), &context);
        let custom_names: Vec<&str> = table
            .entries
            .iter()
            .filter(|entry| entry.spec.source == ToolSource::Cli)
            .map(|entry| entry.spec.name.as_str())
            .collect();
        assert_eq!(custom_names.len(), ROUTE_TABLE_MAX_CUSTOM_TOOLS);
        assert_eq!(custom_names.first().copied(), Some("checksec"));
        assert_eq!(table.omitted_custom, 16 - ROUTE_TABLE_MAX_CUSTOM_TOOLS);
        let rendered = table.render_prompt();
        assert!(rendered.contains("必填:filename,format"));
        assert!(rendered.contains("另有 4 个工具未在本轮路由表列出"));
    }
}
