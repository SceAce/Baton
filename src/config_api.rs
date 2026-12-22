//! Configuration HTTP API: masked effective config view, validated updates
//! with atomic 0600 TOML persistence and targeted connectivity tests.
//!
//! Secrets (`api_key`) are write-only: they are never returned by `GET` or in
//! error messages. Provider/model/pool/role and search/fingerprint changes are
//! hot-applied to the live router/services; server and limit changes require a
//! restart (`restart_required: true`).

use crate::config::{
    config_path_writable, AppConfig, FingerprintMode, ModelConfig, PoolConfig, ProviderConfig,
    ProviderKind, SearchProvider,
};
use crate::engine::AppState;
use crate::error::{AppError, AppResult};
use crate::fingerprint::FingerprintService;
use crate::llm::{ChatOptions, EndpointStyle, ModelRouter, Role, RouterError, RouterErrorKind};
use crate::search::SearchService;
use crate::types::{SearchRequest, SharePolicy};
use crate::workflow::planner_from_app_config_with_tools;
use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// Mutable runtime snapshot of the effective configuration.
pub struct ConfigRuntime {
    effective: RwLock<AppConfig>,
    restart_required: AtomicBool,
}

impl ConfigRuntime {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            effective: RwLock::new(config.clone()),
            restart_required: AtomicBool::new(false),
        }
    }

    pub fn effective_snapshot(&self) -> AppConfig {
        self.effective
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_effective(&self, config: AppConfig, restart_required: bool) {
        let mut guard = self.effective.write().unwrap_or_else(|e| e.into_inner());
        *guard = config;
        self.restart_required
            .store(restart_required, Ordering::SeqCst);
    }

    pub fn restart_required(&self) -> bool {
        self.restart_required.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// GET /api/config views
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct ConfigView {
    pub config_path: String,
    pub config_exists: bool,
    pub writable: bool,
    pub restart_required: bool,
    pub providers: Vec<ProviderView>,
    pub models: Vec<ModelView>,
    pub pools: Vec<PoolView>,
    pub roles: RolesView,
    pub search: SearchView,
    pub fingerprint: FingerprintView,
    pub probe: ProbeView,
    pub limits: LimitsView,
    pub server: ServerView,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProbeView {
    pub enabled: bool,
    pub max_input_chars: usize,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderView {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_configured: bool,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelView {
    pub name: String,
    pub provider: String,
    pub model: String,
    pub temperature: f64,
    pub max_tokens: Option<u64>,
    pub context_length: Option<u64>,
    pub reasoning_effort: Option<String>,
    pub input_cost_per_1k: f64,
    pub output_cost_per_1k: f64,
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PoolView {
    pub name: String,
    pub members: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RolesView {
    pub workflow_main: Option<String>,
    pub exploration: Option<String>,
    pub dialogue_organizer: Option<String>,
    pub dialogue_reasoning: Option<String>,
    pub embedding: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchView {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_configured: bool,
    pub timeout_secs: u64,
    pub max_results: usize,
    pub count: usize,
    pub need_content: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct FingerprintView {
    pub mode: String,
    pub kb_path: String,
    pub index_path: Option<String>,
    pub min_score: f64,
    pub max_candidates: usize,
    pub timeout_secs: u64,
    pub fusion: bool,
    pub kb_share_allowed: bool,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_configured: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct LimitsView {
    pub max_workers: usize,
    pub max_upload_bytes: usize,
    pub max_files: usize,
    pub max_tasks_per_round: usize,
    pub max_rounds_per_problem: u64,
    pub report_batch_wait_ms: u64,
    pub model_hedge_delay_ms: u64,
    pub shell_timeout_secs: u64,
    pub output_limit_bytes: usize,
    pub max_cost_usd: Option<f64>,
    pub max_wall_seconds: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServerView {
    pub bind: String,
    pub data_dir: String,
}

fn non_empty_str(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(crate) fn build_view(cfg: &AppConfig, restart_required: bool) -> ConfigView {
    let router = cfg.effective_router();
    let path = cfg.config_file_path();
    let config_exists = path.is_file();
    let writable = config_path_writable(&path);
    let providers = router
        .providers()
        .iter()
        .map(|(name, provider)| ProviderView {
            name: name.clone(),
            kind: provider.kind.as_str().to_string(),
            base_url: provider.base_url.clone(),
            api_key_env: non_empty_str(provider.api_key_env.as_deref()),
            api_key_configured: provider.api_key_configured(),
            timeout_secs: provider.timeout_secs,
        })
        .collect();
    let models = router
        .models()
        .iter()
        .map(|(name, model)| ModelView {
            name: name.clone(),
            provider: model.provider.clone(),
            model: model.model.clone(),
            temperature: model.temperature,
            max_tokens: model.max_tokens,
            context_length: model.context_length,
            reasoning_effort: model.reasoning_effort.clone(),
            input_cost_per_1k: model.input_cost_per_1k,
            output_cost_per_1k: model.output_cost_per_1k,
            timeout_secs: model.timeout_secs,
        })
        .collect();
    let pools = router
        .pools()
        .iter()
        .map(|(name, pool)| PoolView {
            name: name.clone(),
            members: pool.members.clone(),
        })
        .collect();
    let roles_cfg = router.roles();
    let roles = RolesView {
        workflow_main: roles_cfg.get(Role::WorkflowMain).map(str::to_string),
        exploration: roles_cfg.get(Role::Exploration).map(str::to_string),
        dialogue_organizer: roles_cfg.get(Role::DialogueOrganizer).map(str::to_string),
        dialogue_reasoning: roles_cfg.get(Role::DialogueReasoning).map(str::to_string),
        embedding: roles_cfg.get(Role::Embedding).map(str::to_string),
    };
    let search = SearchView {
        provider: cfg.search.provider.map(|p| p.as_str().to_string()),
        base_url: non_empty_str(cfg.search.base_url.as_deref()),
        api_key_env: non_empty_str(cfg.search.api_key_env.as_deref()),
        api_key_configured: cfg.search.resolved_api_key().is_some(),
        timeout_secs: cfg.search.timeout_secs,
        max_results: cfg.search.max_results,
        count: cfg.search.count,
        need_content: cfg.search.need_content,
    };
    let fingerprint = fingerprint_view(cfg, &router);
    let probe = ProbeView {
        enabled: cfg.probe.enabled,
        max_input_chars: cfg.probe.max_input_chars,
        timeout_secs: cfg.probe.timeout_secs,
    };
    let limits = LimitsView {
        max_workers: cfg.max_workers,
        max_upload_bytes: cfg.max_upload_bytes,
        max_files: cfg.max_files_per_upload,
        max_tasks_per_round: cfg.max_tasks_per_round,
        max_rounds_per_problem: cfg.max_rounds_per_problem,
        report_batch_wait_ms: cfg.report_batch_wait_ms,
        model_hedge_delay_ms: cfg.model_hedge_delay_ms,
        shell_timeout_secs: cfg.shell_timeout_secs,
        output_limit_bytes: cfg.output_limit_bytes,
        max_cost_usd: cfg.limits.max_cost_usd,
        max_wall_seconds: cfg.limits.max_wall_seconds,
    };
    let server = ServerView {
        bind: cfg.bind.clone(),
        data_dir: cfg.data_dir.display().to_string(),
    };
    ConfigView {
        config_path: path.display().to_string(),
        config_exists,
        writable,
        restart_required,
        providers,
        models,
        pools,
        roles,
        search,
        fingerprint,
        probe,
        limits,
        server,
    }
}

fn fingerprint_view(cfg: &AppConfig, router: &ModelRouter) -> FingerprintView {
    let mode = cfg.fingerprint.mode;
    let mut base_url = None;
    let mut model = None;
    let mut api_key_env = non_empty_str(cfg.fingerprint.api_key_env.as_deref());
    let mut api_key_configured = false;
    if matches!(
        mode,
        FingerprintMode::Embedding | FingerprintMode::LocalModel
    ) {
        base_url = non_empty_str(cfg.fingerprint.base_url.as_deref());
        model = non_empty_str(cfg.fingerprint.model.as_deref());
        api_key_configured = cfg.fingerprint.resolved_api_key().is_some();
        if base_url.is_none() || model.is_none() || !api_key_configured || api_key_env.is_none() {
            if let Ok(target) = router.resolve_role(Role::Embedding) {
                if let Some(member) = target.members.first() {
                    if base_url.is_none() {
                        base_url = Some(member.provider.base_url.clone());
                    }
                    if model.is_none() {
                        model = Some(member.model.model.clone());
                    }
                    if !api_key_configured {
                        api_key_configured = member.provider.api_key_configured();
                    }
                    if api_key_env.is_none() {
                        api_key_env = non_empty_str(member.provider.api_key_env.as_deref());
                    }
                }
            }
        }
    }
    FingerprintView {
        mode: mode.as_str().to_string(),
        kb_path: cfg.fingerprint.kb_path.display().to_string(),
        index_path: cfg
            .fingerprint
            .index_path
            .as_ref()
            .map(|path| path.display().to_string()),
        min_score: cfg.fingerprint.min_score,
        max_candidates: cfg.fingerprint.max_candidates,
        timeout_secs: cfg.fingerprint.timeout_secs,
        fusion: cfg.fingerprint.fusion,
        kb_share_allowed: cfg.fingerprint.kb_share_allowed,
        base_url,
        model,
        api_key_env,
        api_key_configured,
    }
}

// ---------------------------------------------------------------------------
// PUT /api/config input and validation
// ---------------------------------------------------------------------------

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ConfigUpdate {
    pub server: Option<ServerInput>,
    pub limits: Option<LimitsInput>,
    pub providers: Option<BTreeMap<String, ProviderInput>>,
    pub models: Option<BTreeMap<String, ModelInput>>,
    pub pools: Option<BTreeMap<String, Vec<String>>>,
    pub roles: Option<BTreeMap<String, Option<String>>>,
    pub search: Option<SearchInput>,
    pub fingerprint: Option<FingerprintInput>,
    pub probe: Option<ProbeInput>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProbeInput {
    enabled: Option<bool>,
    max_input_chars: Option<usize>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ServerInput {
    bind: Option<String>,
    data_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LimitsInput {
    max_workers: Option<usize>,
    max_upload_bytes: Option<usize>,
    max_files: Option<usize>,
    max_tasks_per_round: Option<usize>,
    max_rounds_per_problem: Option<u64>,
    report_batch_wait_ms: Option<u64>,
    model_hedge_delay_ms: Option<u64>,
    shell_timeout_secs: Option<u64>,
    output_limit_bytes: Option<usize>,
    #[serde(default, deserialize_with = "double_option")]
    max_cost_usd: Option<Option<f64>>,
    #[serde(default, deserialize_with = "double_option")]
    max_wall_seconds: Option<Option<u64>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProviderInput {
    kind: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    api_key_env: Option<Option<String>>,
    clear_api_key: Option<bool>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ModelInput {
    provider: Option<String>,
    model: Option<String>,
    temperature: Option<f64>,
    #[serde(default, deserialize_with = "double_option")]
    max_tokens: Option<Option<u64>>,
    #[serde(default, deserialize_with = "double_option")]
    context_length: Option<Option<u64>>,
    #[serde(default, deserialize_with = "double_option")]
    reasoning_effort: Option<Option<String>>,
    input_cost_per_1k: Option<f64>,
    output_cost_per_1k: Option<f64>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchInput {
    #[serde(default, deserialize_with = "double_option")]
    provider: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    base_url: Option<Option<String>>,
    api_key: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    api_key_env: Option<Option<String>>,
    clear_api_key: Option<bool>,
    timeout_secs: Option<u64>,
    max_results: Option<usize>,
    count: Option<usize>,
    need_content: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    ori_question: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    localization: Option<Option<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct FingerprintInput {
    mode: Option<String>,
    kb_path: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    index_path: Option<Option<String>>,
    min_score: Option<f64>,
    max_candidates: Option<usize>,
    timeout_secs: Option<u64>,
    fusion: Option<bool>,
    kb_share_allowed: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    base_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    model: Option<Option<String>>,
    api_key: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    api_key_env: Option<Option<String>>,
    clear_api_key: Option<bool>,
}

fn trim_to_option(value: String) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn apply_secret_update(
    existing_key: Option<String>,
    existing_env: Option<String>,
    api_key: Option<String>,
    api_key_env: Option<Option<String>>,
    clear: Option<bool>,
) -> (Option<String>, Option<String>) {
    if clear == Some(true) {
        return (None, None);
    }
    // An omitted or blank direct key keeps the saved secret; explicit
    // clearing uses `clear_api_key`.
    let key = match api_key {
        Some(value) => trim_to_option(value).or(existing_key),
        None => existing_key,
    };
    let env = match api_key_env {
        Some(value) => value.and_then(trim_to_option),
        None => existing_env,
    };
    (key, env)
}

fn validate_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}

pub(crate) fn build_updated_config(
    current: &AppConfig,
    update: ConfigUpdate,
) -> Result<AppConfig, String> {
    let mut next = current.clone();
    let base_router = current.effective_router();
    next.providers = base_router.providers().clone();
    next.models = base_router.models().clone();
    next.pools = base_router.pools().clone();
    next.roles = base_router.roles().clone();

    if let Some(server) = update.server {
        if let Some(bind) = server.bind {
            let trimmed = bind.trim();
            if trimmed.is_empty() {
                return Err("server.bind 不能为空".to_string());
            }
            next.bind = trimmed.to_string();
        }
        if let Some(dir) = server.data_dir {
            let trimmed = dir.trim();
            if trimmed.is_empty() {
                return Err("server.data_dir 不能为空".to_string());
            }
            next.data_dir = PathBuf::from(trimmed);
        }
    }

    if let Some(limits) = update.limits {
        if let Some(v) = limits.max_workers {
            if v == 0 {
                return Err("limits.max_workers 必须大于 0".to_string());
            }
            next.max_workers = v;
        }
        if let Some(v) = limits.max_upload_bytes {
            // 0 means unlimited.
            next.max_upload_bytes = v;
        }
        if let Some(v) = limits.max_files {
            if v == 0 {
                return Err("limits.max_files 必须大于 0".to_string());
            }
            next.max_files_per_upload = v;
        }
        if let Some(v) = limits.max_tasks_per_round {
            if v == 0 {
                return Err("limits.max_tasks_per_round 必须大于 0".to_string());
            }
            next.max_tasks_per_round = v;
        }
        if let Some(v) = limits.max_rounds_per_problem {
            if v == 0 {
                return Err("limits.max_rounds_per_problem 必须大于 0".to_string());
            }
            next.max_rounds_per_problem = v;
        }
        if let Some(v) = limits.report_batch_wait_ms {
            next.report_batch_wait_ms = v;
        }
        if let Some(v) = limits.model_hedge_delay_ms {
            if v > 60_000 {
                return Err("limits.model_hedge_delay_ms 不能超过 60000".to_string());
            }
            next.model_hedge_delay_ms = v;
        }
        if let Some(v) = limits.shell_timeout_secs {
            if v == 0 {
                return Err("limits.shell_timeout_secs 必须大于 0".to_string());
            }
            next.shell_timeout_secs = v;
        }
        if let Some(v) = limits.output_limit_bytes {
            if v == 0 {
                return Err("limits.output_limit_bytes 必须大于 0".to_string());
            }
            next.output_limit_bytes = v;
        }
        if let Some(v) = limits.max_cost_usd {
            next.limits.max_cost_usd = match v {
                None => None,
                Some(value) => {
                    if !value.is_finite() || value < 0.0 {
                        return Err("limits.max_cost_usd 必须是非负有限数值".to_string());
                    }
                    Some(value)
                }
            };
        }
        if let Some(v) = limits.max_wall_seconds {
            next.limits.max_wall_seconds = v;
        }
    }

    if let Some(providers) = update.providers {
        let mut new_providers = BTreeMap::new();
        for (raw_name, input) in providers {
            let name = raw_name.trim().to_string();
            if name.is_empty() {
                return Err("provider 名称不能为空".to_string());
            }
            let existing = next.providers.get(&name).cloned().unwrap_or_default();
            let kind = match input.kind.as_deref() {
                Some(value) => ProviderKind::parse(value)
                    .ok_or_else(|| format!("providers.{name}.kind 非法：{value}"))?,
                None => existing.kind,
            };
            let base_url = match input.base_url {
                Some(value) => {
                    let trimmed = value.trim().to_string();
                    if trimmed.is_empty() {
                        return Err(format!("providers.{name}.base_url 不能为空"));
                    }
                    trimmed
                }
                None => existing.base_url.clone(),
            };
            if base_url.is_empty() {
                return Err(format!("providers.{name}.base_url 不能为空"));
            }
            if !validate_http_url(&base_url) {
                return Err(format!(
                    "providers.{name}.base_url 不是有效的 http/https URL"
                ));
            }
            let timeout_secs = input.timeout_secs.unwrap_or(if existing.timeout_secs == 0 {
                60
            } else {
                existing.timeout_secs
            });
            if timeout_secs == 0 {
                return Err(format!("providers.{name}.timeout_secs 必须大于 0"));
            }
            let (api_key, api_key_env) = apply_secret_update(
                existing.api_key,
                existing.api_key_env,
                input.api_key,
                input.api_key_env,
                input.clear_api_key,
            );
            new_providers.insert(
                name,
                ProviderConfig {
                    kind,
                    base_url,
                    api_key,
                    api_key_env,
                    timeout_secs,
                },
            );
        }
        next.providers = new_providers;
    }

    if let Some(models) = update.models {
        let mut new_models = BTreeMap::new();
        for (raw_name, input) in models {
            let name = raw_name.trim().to_string();
            if name.is_empty() {
                return Err("model 名称不能为空".to_string());
            }
            let existing = next.models.get(&name).cloned().unwrap_or_default();
            let provider = match input.provider {
                Some(value) => trim_to_option(value)
                    .ok_or_else(|| format!("models.{name}.provider 不能为空"))?,
                None => {
                    if existing.provider.trim().is_empty() {
                        return Err(format!("models.{name}.provider 不能为空"));
                    }
                    existing.provider.clone()
                }
            };
            let model = match input.model {
                Some(value) => {
                    trim_to_option(value).ok_or_else(|| format!("models.{name}.model 不能为空"))?
                }
                None => {
                    if existing.model.trim().is_empty() {
                        return Err(format!("models.{name}.model 不能为空"));
                    }
                    existing.model.clone()
                }
            };
            let temperature = input.temperature.unwrap_or(existing.temperature);
            if !temperature.is_finite() {
                return Err(format!("models.{name}.temperature 不是有限数值"));
            }
            let max_tokens = match input.max_tokens {
                Some(None) => None,
                Some(Some(value)) => {
                    crate::config::validate_model_limits(&name, Some(value), None)?;
                    Some(value)
                }
                None => existing.max_tokens,
            };
            let context_length = match input.context_length {
                Some(None) => None,
                Some(Some(value)) => {
                    crate::config::validate_model_limits(&name, None, Some(value))?;
                    Some(value)
                }
                None => existing.context_length,
            };
            let reasoning_effort = match input.reasoning_effort {
                Some(None) => None,
                Some(Some(value)) => {
                    crate::config::normalize_model_reasoning_effort(&name, Some(&value))?
                }
                None => existing.reasoning_effort,
            };
            let input_cost = input
                .input_cost_per_1k
                .unwrap_or(existing.input_cost_per_1k);
            let output_cost = input
                .output_cost_per_1k
                .unwrap_or(existing.output_cost_per_1k);
            if !input_cost.is_finite() || input_cost < 0.0 {
                return Err(format!(
                    "models.{name}.input_cost_per_1k 必须是非负有限数值"
                ));
            }
            if !output_cost.is_finite() || output_cost < 0.0 {
                return Err(format!(
                    "models.{name}.output_cost_per_1k 必须是非负有限数值"
                ));
            }
            let timeout_secs = input.timeout_secs.unwrap_or(if existing.timeout_secs == 0 {
                60
            } else {
                existing.timeout_secs
            });
            if timeout_secs == 0 {
                return Err(format!("models.{name}.timeout_secs 必须大于 0"));
            }
            new_models.insert(
                name,
                ModelConfig {
                    provider,
                    model,
                    temperature,
                    max_tokens,
                    context_length,
                    reasoning_effort,
                    input_cost_per_1k: input_cost,
                    output_cost_per_1k: output_cost,
                    timeout_secs,
                },
            );
        }
        next.models = new_models;
    }

    if let Some(pools) = update.pools {
        let mut new_pools = BTreeMap::new();
        for (raw_name, members_raw) in pools {
            let name = raw_name.trim().to_string();
            if name.is_empty() {
                return Err("pool 名称不能为空".to_string());
            }
            if members_raw.is_empty() {
                return Err(format!("模型池 {name} 不能为空"));
            }
            let mut members = Vec::with_capacity(members_raw.len());
            for member in members_raw {
                let trimmed = member.trim().to_string();
                if trimmed.is_empty() {
                    return Err(format!("模型池 {name} 包含空成员"));
                }
                members.push(trimmed);
            }
            new_pools.insert(name, PoolConfig { members });
        }
        next.pools = new_pools;
    }

    if let Some(roles) = update.roles {
        for (raw_role, value) in roles {
            let role =
                Role::parse(&raw_role).ok_or_else(|| format!("roles 包含未知角色：{raw_role}"))?;
            next.roles.set(role, value.and_then(trim_to_option));
        }
    }

    if let Some(search) = update.search {
        if let Some(provider) = search.provider {
            match provider {
                None => next.search.provider = None,
                Some(value) => {
                    let trimmed = value.trim();
                    if trimmed.is_empty()
                        || matches!(
                            trimmed.to_ascii_lowercase().as_str(),
                            "unconfigured" | "none"
                        )
                    {
                        next.search.provider = None;
                    } else {
                        next.search.provider = Some(
                            SearchProvider::parse(trimmed)
                                .ok_or_else(|| format!("search.provider 非法：{value}"))?,
                        );
                    }
                }
            }
        }
        if let Some(value) = search.base_url {
            next.search.base_url = value.and_then(trim_to_option);
        }
        let (api_key, api_key_env) = apply_secret_update(
            next.search.api_key.clone(),
            next.search.api_key_env.clone(),
            search.api_key,
            search.api_key_env,
            search.clear_api_key,
        );
        next.search.api_key = api_key;
        next.search.api_key_env = api_key_env;
        if let Some(timeout) = search.timeout_secs {
            if timeout == 0 {
                return Err("search.timeout_secs 必须大于 0".to_string());
            }
            next.search.timeout_secs = timeout;
        }
        if let Some(max_results) = search.max_results {
            next.search.max_results = max_results;
            if search.count.is_none() {
                next.search.count = max_results.clamp(1, 50);
            }
        }
        if let Some(count) = search.count {
            next.search.count = count;
        }
        if let Some(need_content) = search.need_content {
            next.search.need_content = need_content;
        }
        if let Some(value) = search.ori_question {
            next.search.ori_question = value.and_then(trim_to_option);
        }
        if let Some(value) = search.localization {
            next.search.localization = value.and_then(trim_to_option);
        }
    }

    if let Some(fp) = update.fingerprint {
        if let Some(mode) = fp.mode {
            let trimmed = mode.trim();
            if !trimmed.is_empty() {
                next.fingerprint.mode = FingerprintMode::parse(trimmed)
                    .ok_or_else(|| format!("fingerprint.mode 非法：{mode}"))?;
            }
        }
        if let Some(kb_path) = fp.kb_path {
            let trimmed = kb_path.trim();
            if trimmed.is_empty() {
                return Err("fingerprint.kb_path 不能为空".to_string());
            }
            next.fingerprint.kb_path = PathBuf::from(trimmed);
        }
        if let Some(value) = fp.index_path {
            next.fingerprint.index_path = value.and_then(trim_to_option).map(PathBuf::from);
        }
        if let Some(min_score) = fp.min_score {
            if !min_score.is_finite() || !(0.0..=1.0).contains(&min_score) {
                return Err("fingerprint.min_score 必须在 0 到 1 之间".to_string());
            }
            next.fingerprint.min_score = min_score;
        }
        if let Some(max_candidates) = fp.max_candidates {
            if max_candidates == 0 {
                return Err("fingerprint.max_candidates 必须大于 0".to_string());
            }
            next.fingerprint.max_candidates = max_candidates;
        }
        if let Some(timeout) = fp.timeout_secs {
            if timeout == 0 {
                return Err("fingerprint.timeout_secs 必须大于 0".to_string());
            }
            next.fingerprint.timeout_secs = timeout;
        }
        if let Some(fusion) = fp.fusion {
            next.fingerprint.fusion = fusion;
        }
        if let Some(allowed) = fp.kb_share_allowed {
            next.fingerprint.kb_share_allowed = allowed;
        }
        if let Some(value) = fp.base_url {
            next.fingerprint.base_url = value.and_then(trim_to_option);
        }
        if let Some(value) = fp.model {
            next.fingerprint.model = value.and_then(trim_to_option);
        }
        let (api_key, api_key_env) = apply_secret_update(
            next.fingerprint.api_key.clone(),
            next.fingerprint.api_key_env.clone(),
            fp.api_key,
            fp.api_key_env,
            fp.clear_api_key,
        );
        next.fingerprint.api_key = api_key;
        next.fingerprint.api_key_env = api_key_env;
    }

    if let Some(probe) = update.probe {
        if let Some(enabled) = probe.enabled {
            next.probe.enabled = enabled;
        }
        if let Some(max_input_chars) = probe.max_input_chars {
            next.probe.max_input_chars = max_input_chars;
        }
        if let Some(timeout_secs) = probe.timeout_secs {
            next.probe.timeout_secs = timeout_secs;
        }
    }

    validate_updated_config(&next)?;
    next.legacy_endpoint_style = false;
    next.refresh_derived_views_from_catalog();
    Ok(next)
}

pub(crate) fn validate_updated_config(cfg: &AppConfig) -> Result<(), String> {
    for (name, provider) in &cfg.providers {
        if !validate_http_url(&provider.base_url) {
            return Err(format!(
                "providers.{name}.base_url 不是有效的 http/https URL"
            ));
        }
        if provider.timeout_secs == 0 {
            return Err(format!("providers.{name}.timeout_secs 必须大于 0"));
        }
    }
    for (name, model) in &cfg.models {
        if !cfg.providers.contains_key(model.provider.trim()) {
            return Err(format!(
                "models.{name} 引用了不存在的 provider：{}",
                model.provider
            ));
        }
        if model.model.trim().is_empty() {
            return Err(format!("models.{name}.model 不能为空"));
        }
        if !model.temperature.is_finite() {
            return Err(format!("models.{name}.temperature 不是有限数值"));
        }
        crate::config::validate_model_tokens_and_effort(
            name,
            model.max_tokens,
            model.context_length,
            model.reasoning_effort.as_deref(),
        )?;
        if model.timeout_secs == 0 {
            return Err(format!("models.{name}.timeout_secs 必须大于 0"));
        }
    }
    for (name, pool) in &cfg.pools {
        if pool.members.is_empty() {
            return Err(format!("模型池 {name} 不能为空"));
        }
        for member in &pool.members {
            if !cfg.models.contains_key(member.trim()) {
                return Err(format!("模型池 {name} 引用了不存在的模型：{member}"));
            }
        }
    }
    for role in Role::ALL {
        if let Some(target) = cfg.roles.get(role) {
            if !cfg.pools.contains_key(target) && !cfg.models.contains_key(target) {
                return Err(format!(
                    "角色 {} 引用了不存在的模型或模型池：{target}",
                    role.as_str()
                ));
            }
        }
    }
    for (name, provider) in &cfg.providers {
        if let Some(env) = provider.api_key_env.as_deref() {
            if !crate::config::is_valid_env_name(env) {
                return Err(format!(
                    "providers.{name}.api_key_env 必须是环境变量名（字母/下划线开头，仅含字母数字下划线），不能填入密钥本身"
                ));
            }
        }
    }
    if let Some(env) = cfg.search.api_key_env.as_deref() {
        if !crate::config::is_valid_env_name(env) {
            return Err(
                "search.api_key_env 必须是环境变量名（字母/下划线开头，仅含字母数字下划线），不能填入密钥本身；请把密钥填入 api_key 字段"
                    .to_string(),
            );
        }
    }
    if let Some(env) = cfg.fingerprint.api_key_env.as_deref() {
        if !crate::config::is_valid_env_name(env) {
            return Err(
                "fingerprint.api_key_env 必须是环境变量名（字母/下划线开头，仅含字母数字下划线），不能填入密钥本身"
                    .to_string(),
            );
        }
    }
    crate::config::validate_optional_http_url("search.base_url", cfg.search.base_url.as_deref())?;
    crate::config::validate_optional_http_url(
        "fingerprint.base_url",
        cfg.fingerprint.base_url.as_deref(),
    )?;
    if cfg.search.timeout_secs == 0 {
        return Err("search.timeout_secs 必须大于 0".to_string());
    }
    if !(1..=20).contains(&cfg.search.max_results) {
        return Err("search.max_results 必须在 1 到 20 之间".to_string());
    }
    if !(1..=50).contains(&cfg.search.count) {
        return Err("search.count 必须在 1 到 50 之间".to_string());
    }
    if !cfg.fingerprint.min_score.is_finite() || !(0.0..=1.0).contains(&cfg.fingerprint.min_score) {
        return Err("fingerprint.min_score 必须在 0 到 1 之间".to_string());
    }
    if cfg.fingerprint.max_candidates == 0 {
        return Err("fingerprint.max_candidates 必须大于 0".to_string());
    }
    if cfg.fingerprint.timeout_secs == 0 {
        return Err("fingerprint.timeout_secs 必须大于 0".to_string());
    }
    crate::config::validate_probe_config(&cfg.probe)?;
    Ok(())
}

fn restart_required_changes(old: &AppConfig, new: &AppConfig) -> bool {
    old.bind != new.bind
        || old.data_dir != new.data_dir
        || old.max_workers != new.max_workers
        || old.max_upload_bytes != new.max_upload_bytes
        || old.max_files_per_upload != new.max_files_per_upload
        || old.max_tasks_per_round != new.max_tasks_per_round
        || old.max_rounds_per_problem != new.max_rounds_per_problem
        || old.event_retention != new.event_retention
        || old.shell_timeout_secs != new.shell_timeout_secs
        || old.output_limit_bytes != new.output_limit_bytes
        || old.limits.max_cost_usd != new.limits.max_cost_usd
        || old.limits.max_wall_seconds != new.limits.max_wall_seconds
}

// ---------------------------------------------------------------------------
// TOML persistence (atomic, 0600, preserves unknown fields)
// ---------------------------------------------------------------------------

fn take_section(root: &mut toml::Table, name: &str) -> toml::Table {
    match root.remove(name) {
        Some(toml::Value::Table(table)) => table,
        _ => toml::Table::new(),
    }
}

fn toml_int(value: u64) -> toml::Value {
    toml::Value::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

fn insert_string(table: &mut toml::Table, key: &str, value: &str) {
    table.insert(key.to_string(), toml::Value::String(value.to_string()));
}

fn insert_opt_string(table: &mut toml::Table, key: &str, value: Option<&str>) {
    match value {
        Some(value) => insert_string(table, key, value),
        None => {
            table.remove(key);
        }
    }
}

fn serialize_config_toml(existing: Option<&str>, cfg: &AppConfig) -> Result<String, String> {
    let mut root: toml::Table = match existing {
        Some(text) if !text.trim().is_empty() => match toml::from_str::<toml::Value>(text) {
            Ok(toml::Value::Table(table)) => table,
            Ok(_) => return Err("现有配置文件根节点不是 TOML 表，未覆盖写入".to_string()),
            Err(error) => {
                return Err(format!(
                    "现有配置文件不是合法的 TOML，拒绝覆盖写入：{error}"
                ))
            }
        },
        _ => toml::Table::new(),
    };

    // [server]
    {
        let mut section = take_section(&mut root, "server");
        insert_string(&mut section, "bind", &cfg.bind);
        insert_string(
            &mut section,
            "data_dir",
            &cfg.data_dir.display().to_string(),
        );
        root.insert("server".to_string(), toml::Value::Table(section));
    }

    // [limits]
    {
        let mut section = take_section(&mut root, "limits");
        section.insert("max_workers".to_string(), toml_int(cfg.max_workers as u64));
        section.insert(
            "max_upload_bytes".to_string(),
            toml_int(cfg.max_upload_bytes as u64),
        );
        section.insert(
            "max_files".to_string(),
            toml_int(cfg.max_files_per_upload as u64),
        );
        section.insert(
            "max_tasks_per_round".to_string(),
            toml_int(cfg.max_tasks_per_round as u64),
        );
        section.insert(
            "max_rounds_per_problem".to_string(),
            toml_int(cfg.max_rounds_per_problem),
        );
        section.insert(
            "report_batch_wait_ms".to_string(),
            toml_int(cfg.report_batch_wait_ms),
        );
        section.insert(
            "model_hedge_delay_ms".to_string(),
            toml_int(cfg.model_hedge_delay_ms),
        );
        section.insert(
            "shell_timeout_secs".to_string(),
            toml_int(cfg.shell_timeout_secs),
        );
        section.insert(
            "output_limit_bytes".to_string(),
            toml_int(cfg.output_limit_bytes as u64),
        );
        match cfg.limits.max_cost_usd {
            Some(value) => {
                section.insert("max_cost_usd".to_string(), toml::Value::Float(value));
            }
            None => {
                section.remove("max_cost_usd");
            }
        }
        match cfg.limits.max_wall_seconds {
            Some(value) => {
                section.insert("max_wall_seconds".to_string(), toml_int(value));
            }
            None => {
                section.remove("max_wall_seconds");
            }
        }
        root.insert("limits".to_string(), toml::Value::Table(section));
    }

    // [providers.<name>]
    {
        let mut old = take_section(&mut root, "providers");
        let mut table = toml::Table::new();
        for (name, provider) in &cfg.providers {
            let mut entry = match old.remove(name) {
                Some(toml::Value::Table(entry)) => entry,
                _ => toml::Table::new(),
            };
            insert_string(&mut entry, "kind", provider.kind.as_str());
            insert_string(&mut entry, "base_url", &provider.base_url);
            entry.insert("timeout_secs".to_string(), toml_int(provider.timeout_secs));
            insert_opt_string(&mut entry, "api_key", provider.api_key.as_deref());
            insert_opt_string(&mut entry, "api_key_env", provider.api_key_env.as_deref());
            table.insert(name.clone(), toml::Value::Table(entry));
        }
        root.insert("providers".to_string(), toml::Value::Table(table));
    }

    // [models.<name>]
    {
        let mut old = take_section(&mut root, "models");
        let mut table = toml::Table::new();
        for (name, model) in &cfg.models {
            let mut entry = match old.remove(name) {
                Some(toml::Value::Table(entry)) => entry,
                _ => toml::Table::new(),
            };
            insert_string(&mut entry, "provider", &model.provider);
            insert_string(&mut entry, "model", &model.model);
            entry.insert(
                "temperature".to_string(),
                toml::Value::Float(model.temperature),
            );
            match model.max_tokens {
                Some(value) => {
                    entry.insert("max_tokens".to_string(), toml_int(value));
                }
                None => {
                    entry.remove("max_tokens");
                }
            }
            match model.context_length {
                Some(value) => {
                    entry.insert("context_length".to_string(), toml_int(value));
                }
                None => {
                    entry.remove("context_length");
                }
            }
            let reasoning_effort =
                crate::config::normalize_reasoning_effort(model.reasoning_effort.as_deref())
                    .ok()
                    .flatten();
            insert_opt_string(&mut entry, "reasoning_effort", reasoning_effort.as_deref());
            entry.insert(
                "input_cost_per_1k".to_string(),
                toml::Value::Float(model.input_cost_per_1k),
            );
            entry.insert(
                "output_cost_per_1k".to_string(),
                toml::Value::Float(model.output_cost_per_1k),
            );
            entry.insert("timeout_secs".to_string(), toml_int(model.timeout_secs));
            table.insert(name.clone(), toml::Value::Table(entry));
        }
        root.insert("models".to_string(), toml::Value::Table(table));
    }

    // [pools.<name>]
    {
        let mut old = take_section(&mut root, "pools");
        let mut table = toml::Table::new();
        for (name, pool) in &cfg.pools {
            let mut entry = match old.remove(name) {
                Some(toml::Value::Table(entry)) => entry,
                _ => toml::Table::new(),
            };
            entry.insert(
                "members".to_string(),
                toml::Value::Array(
                    pool.members
                        .iter()
                        .cloned()
                        .map(toml::Value::String)
                        .collect(),
                ),
            );
            table.insert(name.clone(), toml::Value::Table(entry));
        }
        root.insert("pools".to_string(), toml::Value::Table(table));
    }

    // [roles]
    {
        let mut section = take_section(&mut root, "roles");
        for role in Role::ALL {
            let key = role.as_str();
            match cfg.roles.get(role) {
                Some(target) => insert_string(&mut section, key, target),
                None => {
                    section.remove(key);
                }
            }
        }
        root.insert("roles".to_string(), toml::Value::Table(section));
    }

    // [search]
    {
        let mut section = take_section(&mut root, "search");
        insert_opt_string(
            &mut section,
            "provider",
            cfg.search.provider.map(|p| p.as_str()),
        );
        insert_opt_string(&mut section, "base_url", cfg.search.base_url.as_deref());
        insert_opt_string(&mut section, "api_key", cfg.search.api_key.as_deref());
        insert_opt_string(
            &mut section,
            "api_key_env",
            cfg.search.api_key_env.as_deref(),
        );
        section.insert(
            "timeout_secs".to_string(),
            toml_int(cfg.search.timeout_secs),
        );
        section.insert(
            "max_results".to_string(),
            toml_int(cfg.search.max_results as u64),
        );
        section.insert("count".to_string(), toml_int(cfg.search.count as u64));
        section.insert(
            "need_content".to_string(),
            toml::Value::Boolean(cfg.search.need_content),
        );
        insert_opt_string(
            &mut section,
            "ori_question",
            cfg.search.ori_question.as_deref(),
        );
        insert_opt_string(
            &mut section,
            "localization",
            cfg.search.localization.as_deref(),
        );
        root.insert("search".to_string(), toml::Value::Table(section));
    }

    // [fingerprint]
    {
        let mut section = take_section(&mut root, "fingerprint");
        insert_string(&mut section, "mode", cfg.fingerprint.mode.as_str());
        insert_string(
            &mut section,
            "kb_path",
            &cfg.fingerprint.kb_path.display().to_string(),
        );
        insert_opt_string(
            &mut section,
            "index_path",
            cfg.fingerprint
                .index_path
                .as_ref()
                .map(|path| path.display().to_string())
                .as_deref(),
        );
        section.insert(
            "min_score".to_string(),
            toml::Value::Float(cfg.fingerprint.min_score),
        );
        section.insert(
            "max_candidates".to_string(),
            toml_int(cfg.fingerprint.max_candidates as u64),
        );
        section.insert(
            "timeout_secs".to_string(),
            toml_int(cfg.fingerprint.timeout_secs),
        );
        section.insert(
            "fusion".to_string(),
            toml::Value::Boolean(cfg.fingerprint.fusion),
        );
        section.insert(
            "kb_share_allowed".to_string(),
            toml::Value::Boolean(cfg.fingerprint.kb_share_allowed),
        );
        insert_opt_string(
            &mut section,
            "base_url",
            cfg.fingerprint.base_url.as_deref(),
        );
        insert_opt_string(&mut section, "model", cfg.fingerprint.model.as_deref());
        insert_opt_string(&mut section, "api_key", cfg.fingerprint.api_key.as_deref());
        insert_opt_string(
            &mut section,
            "api_key_env",
            cfg.fingerprint.api_key_env.as_deref(),
        );
        root.insert("fingerprint".to_string(), toml::Value::Table(section));
    }

    // [embedding_service]
    {
        let mut section = take_section(&mut root, "embedding_service");
        section.insert(
            "auto_start".to_string(),
            toml::Value::Boolean(cfg.embedding_service.auto_start),
        );
        insert_opt_string(
            &mut section,
            "python",
            cfg.embedding_service
                .python
                .as_ref()
                .map(|p| p.display().to_string())
                .as_deref(),
        );
        insert_string(
            &mut section,
            "script",
            &cfg.embedding_service.script.display().to_string(),
        );
        insert_opt_string(
            &mut section,
            "model",
            cfg.embedding_service
                .model
                .as_ref()
                .map(|p| p.display().to_string())
                .as_deref(),
        );
        section.insert(
            "startup_timeout_secs".to_string(),
            toml_int(cfg.embedding_service.startup_timeout_secs),
        );
        insert_opt_string(
            &mut section,
            "log_path",
            cfg.embedding_service
                .log_path
                .as_ref()
                .map(|p| p.display().to_string())
                .as_deref(),
        );
        root.insert("embedding_service".to_string(), toml::Value::Table(section));
    }

    // [probe]
    {
        let mut section = take_section(&mut root, "probe");
        section.insert(
            "enabled".to_string(),
            toml::Value::Boolean(cfg.probe.enabled),
        );
        section.insert(
            "max_input_chars".to_string(),
            toml_int(cfg.probe.max_input_chars as u64),
        );
        section.insert("timeout_secs".to_string(), toml_int(cfg.probe.timeout_secs));
        root.insert("probe".to_string(), toml::Value::Table(section));
    }

    // [dialogue]
    {
        let mut section = take_section(&mut root, "dialogue");
        section.insert(
            "timeout_secs".to_string(),
            toml_int(cfg.dialogue.timeout_secs),
        );
        root.insert("dialogue".to_string(), toml::Value::Table(section));
    }

    // Tool configuration lives in tools.toml / ssh_hosts.toml; remove legacy
    // sections if an older config.toml still has them.
    root.remove("tool_settings");
    root.remove("custom_tools");

    toml::to_string_pretty(&root).map_err(|error| format!("序列化配置失败：{error}"))
}

fn atomic_write_config(path: &Path, data: &[u8]) -> Result<(), String> {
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
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        use std::io::Write;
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

fn write_config_file(path: &Path, cfg: &AppConfig) -> Result<(), String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("无法读取现有配置文件 {}：{error}", path.display())),
    };
    let text = serialize_config_toml(existing.as_deref(), cfg)?;
    atomic_write_config(path, text.as_bytes())
}

// ---------------------------------------------------------------------------
// Hot reload
// ---------------------------------------------------------------------------

fn apply_hot_reload(state: &Arc<AppState>, cfg: &AppConfig) {
    let router = Arc::new(cfg.effective_router());
    if let Some(reloadable) = &state.reloadable_planner {
        reloadable.replace(planner_from_app_config_with_tools(
            cfg,
            Some(router.clone()),
            (*state.tools).clone(),
        ));
    }
    state.executor.set_live_config(cfg);
    let state_for_embedding = state.clone();
    tokio::spawn(async move {
        state_for_embedding.ensure_embedding_service().await;
    });
    state.executor.search.reconfigure(cfg.search.clone());
    state
        .fingerprint
        .reconfigure(&cfg.fingerprint, Some(router.clone()));
    state.executor.set_router(router.clone());
    if cfg.dialogue_roles_configured() {
        state.executor.dialogue.reconfigure(
            &cfg.dialogue,
            Some(router.clone()),
            cfg.legacy_endpoint_style,
        );
    } else {
        state
            .executor
            .dialogue
            .reconfigure(&cfg.dialogue, None, true);
    }
}

/// Persist `next` atomically, update the runtime effective config and hot
/// reload all configurable services/tools/planner. Shared by `/api/config` and
/// the tool CRUD API.
pub(crate) fn apply_config_change(
    state: &Arc<AppState>,
    mut next: AppConfig,
) -> AppResult<AppConfig> {
    let current = state.config_runtime.effective_snapshot();
    let path = next.config_file_path();
    write_config_file(&path, &next)
        .map_err(|message| AppError::new(500, "config_write_failed", message))?;
    next.config_path = Some(path.clone());
    next.config_exists = true;
    let restart_required =
        restart_required_changes(&current, &next) || state.config_runtime.restart_required();
    state
        .config_runtime
        .set_effective(next.clone(), restart_required);
    apply_hot_reload(state, &next);
    Ok(next)
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

pub async fn get_config(State(state): State<Arc<AppState>>) -> Json<ConfigView> {
    let cfg = state.config_runtime.effective_snapshot();
    Json(build_view(&cfg, state.config_runtime.restart_required()))
}

pub async fn put_config(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ConfigUpdate>, JsonRejection>,
) -> AppResult<Response> {
    let update = match payload {
        Ok(Json(update)) => update,
        Err(rejection) => {
            return Err(AppError::bad_request(
                "invalid_json",
                format!("请求 JSON 无效：{}", rejection.body_text()),
            ))
        }
    };
    let current = state.config_runtime.effective_snapshot();
    let next = build_updated_config(&current, update)
        .map_err(|message| AppError::bad_request("invalid_config", message))?;
    let next = apply_config_change(&state, next)?;
    let restart_required = state.config_runtime.restart_required();
    let view = build_view(&next, restart_required);
    Ok(Json(json!({
        "ok": true,
        "config": view,
        "applied": true,
        "restart_required": restart_required,
    }))
    .into_response())
}

#[derive(Debug, Deserialize)]
pub struct ConfigTestRequest {
    pub target: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn test_config(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ConfigTestRequest>, JsonRejection>,
) -> AppResult<Json<Value>> {
    let request = match payload {
        Ok(Json(request)) => request,
        Err(rejection) => {
            return Err(AppError::bad_request(
                "invalid_json",
                format!("请求 JSON 无效：{}", rejection.body_text()),
            ))
        }
    };
    let cfg = state.config_runtime.effective_snapshot();
    Ok(Json(run_config_test(&cfg, &request).await))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProviderModelsRequest {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub timeout_secs: Option<u64>,
    pub kind: Option<String>,
}

struct ProviderModelsTarget {
    base_url: String,
    api_key: Option<String>,
    timeout_secs: u64,
    provider: String,
}

fn invalid_provider_models(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_provider_request", message)
}

fn resolve_provider_models_target(
    cfg: &AppConfig,
    request: ProviderModelsRequest,
) -> AppResult<ProviderModelsTarget> {
    if let Some(kind) = request
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if ProviderKind::parse(kind).is_none() {
            return Err(invalid_provider_models(format!(
                "kind 仅支持 openai_compatible：{kind}"
            )));
        }
    }
    let providers = cfg.effective_router().providers().clone();
    let requested_provider = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let saved = requested_provider
        .as_deref()
        .and_then(|name| providers.get(name).cloned());

    let base_url = request
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            saved
                .as_ref()
                .map(|provider| provider.base_url.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| invalid_provider_models("缺少 base_url"))?;
    if !validate_http_url(&base_url) {
        return Err(invalid_provider_models(
            "base_url 不是有效的 http/https URL",
        ));
    }

    let timeout_secs = match request.timeout_secs {
        Some(value) => {
            if !(1..=300).contains(&value) {
                return Err(invalid_provider_models("timeout_secs 必须在 1 到 300 之间"));
            }
            value
        }
        None => saved
            .as_ref()
            .map(|provider| provider.timeout_secs.clamp(1, 300))
            .unwrap_or(30),
    };

    let explicit_key = request
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_env = request
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let api_key = if let Some(key) = explicit_key {
        Some(key.to_string())
    } else if let Some(env_name) = explicit_env {
        if !crate::config::is_valid_env_name(env_name) {
            return Err(invalid_provider_models(
                "api_key_env 必须是环境变量名（字母/下划线开头，仅含字母数字下划线），不能填入密钥本身",
            ));
        }
        let value = std::env::var(env_name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        match value {
            Some(value) => Some(value),
            None => {
                return Err(invalid_provider_models(format!(
                    "环境变量 {env_name} 未设置或为空"
                )))
            }
        }
    } else {
        saved
            .as_ref()
            .and_then(|provider| provider.resolved_api_key())
    };

    let provider = requested_provider.unwrap_or_else(|| "custom".to_string());
    Ok(ProviderModelsTarget {
        base_url,
        api_key,
        timeout_secs,
        provider,
    })
}

fn safe_model_list_error(error: &crate::llm::OpenAiError) -> String {
    use crate::llm::{OpenAiError, ResponseIssue};
    match error {
        OpenAiError::InvalidUrl => "目标服务 base_url 无效".to_string(),
        OpenAiError::Timeout { timeout_secs } => {
            format!("请求超时（超过 {timeout_secs} 秒）")
        }
        OpenAiError::Connect => "连接失败：无法连接目标服务".to_string(),
        OpenAiError::Transport => "请求失败：目标服务连接异常".to_string(),
        OpenAiError::Http(status) => format!("目标服务返回 HTTP {status}"),
        OpenAiError::InvalidResponse { issue, .. } => match issue {
            ResponseIssue::NotJson => "目标服务响应不是合法 JSON".to_string(),
            ResponseIssue::TooLarge => "目标服务响应体过大".to_string(),
            ResponseIssue::MissingContent => "目标服务响应缺少必要字段".to_string(),
            ResponseIssue::EmptyContent => "目标服务响应为空".to_string(),
            ResponseIssue::BadContent(detail) | ResponseIssue::BadPayload(detail) => {
                format!("目标服务响应格式错误：{detail}")
            }
            ResponseIssue::Truncated { .. } => format!(
                "目标服务响应格式错误：模型响应被 max_tokens 截断（{}）",
                issue.truncation_diagnostic().unwrap_or_default()
            ),
        },
    }
}

/// `POST /api/config/provider-models`: fetch the upstream model list for a
/// saved or temporary provider without modifying any configuration or state.
pub async fn provider_models(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<ProviderModelsRequest>, JsonRejection>,
) -> AppResult<Json<Value>> {
    let request = match payload {
        Ok(Json(request)) => request,
        Err(rejection) => {
            return Err(AppError::bad_request(
                "invalid_json",
                format!("请求 JSON 无效：{}", rejection.body_text()),
            ))
        }
    };
    let cfg = state.config_runtime.effective_snapshot();
    let target = resolve_provider_models_target(&cfg, request)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| AppError::internal("无法创建 HTTP 客户端"))?;
    let outcome = crate::llm::openai::list_models_detailed(
        &client,
        &target.base_url,
        target.api_key.as_deref(),
        target.timeout_secs,
    )
    .await;
    Ok(Json(match outcome {
        Ok(models) => {
            let count = models.len();
            json!({
                "ok": true,
                "models": models,
                "count": count,
                "provider": target.provider,
            })
        }
        Err(error) => test_failure(safe_model_list_error(&error)),
    }))
}

fn test_failure(error: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "error": error.into(),
    })
}

fn test_success(
    detail: impl Into<String>,
    latency_ms: u64,
    model: Option<String>,
    provider: Option<String>,
) -> Value {
    json!({
        "ok": true,
        "detail": detail.into(),
        "latency_ms": latency_ms,
        "model": model,
        "provider": provider,
    })
}

fn safe_router_error(error: &RouterError) -> String {
    match &error.kind {
        RouterErrorKind::Unconfigured => error.message.clone(),
        RouterErrorKind::InvalidUrl => "目标服务 base_url 无效".to_string(),
        RouterErrorKind::Timeout { timeout_secs } => {
            format!("请求超时（超过 {timeout_secs} 秒）")
        }
        RouterErrorKind::Connect => "无法连接目标服务".to_string(),
        RouterErrorKind::Transport => "目标服务请求失败".to_string(),
        RouterErrorKind::Http { status } => format!("目标服务返回 HTTP {status}"),
        RouterErrorKind::InvalidResponse(_) => "目标服务响应格式无效".to_string(),
    }
}

const TEST_SYSTEM_PROMPT: &str = "You are a connectivity probe. Reply with OK.";
// Reasoning models may spend tokens on reasoning before emitting content, so a
// tiny cap can yield an empty `content` even when the endpoint is healthy.
const TEST_MAX_TOKENS: u64 = 1024;
const TEST_USER_PROMPT: &str = "ping";
const TEST_EMBEDDING_TEXT: &str = "baton config test";
const TEST_SEARCH_QUERY: &str = "baton config test";

async fn probe_chat(model_or_pool: &str, router: &ModelRouter, started: Instant) -> Value {
    let options = ChatOptions {
        system: TEST_SYSTEM_PROMPT,
        user: TEST_USER_PROMPT,
        temperature: None,
        max_tokens: Some(TEST_MAX_TOKENS),
        endpoint_style: EndpointStyle::OpenAiCompatible,
        user_agent: Some("Baton/0.1"),
    };
    match router.chat_target(model_or_pool, &options).await {
        Ok(result) => test_success(
            "模型连通测试成功",
            elapsed_ms(started),
            Some(result.model),
            Some(result.provider),
        ),
        Err(error) => test_failure(safe_router_error(&error)),
    }
}

async fn probe_embeddings(model_or_pool: &str, router: &ModelRouter, started: Instant) -> Value {
    let inputs = vec![TEST_EMBEDDING_TEXT.to_string()];
    match router.embeddings_target(model_or_pool, &inputs).await {
        Ok(result) => {
            let dimension = result.vectors.first().map(|v| v.len()).unwrap_or(0);
            test_success(
                format!("嵌入连通测试成功（维度 {dimension}）"),
                elapsed_ms(started),
                Some(result.model),
                Some(result.provider),
            )
        }
        Err(error) => test_failure(safe_router_error(&error)),
    }
}

async fn run_config_test(cfg: &AppConfig, request: &ConfigTestRequest) -> Value {
    let target = request.target.trim().to_ascii_lowercase();
    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let router = cfg.effective_router();
    let started = Instant::now();
    match target.as_str() {
        "provider" => {
            if name.is_empty() {
                return test_failure("缺少 name 参数");
            }
            if !router.providers().contains_key(&name) {
                return test_failure(format!("未找到 provider：{name}"));
            }
            let provider_models: Vec<String> = router
                .models()
                .iter()
                .filter(|(_, model)| model.provider.trim() == name)
                .map(|(model_name, _)| model_name.clone())
                .collect();
            let chat_model = provider_models
                .iter()
                .find(|model_name| !router.target_uses_embedding_role(model_name.as_str()))
                .cloned();
            let embedding_model = provider_models
                .iter()
                .find(|model_name| router.target_uses_embedding_role(model_name.as_str()))
                .cloned();
            match (chat_model, embedding_model) {
                (Some(model_name), _) => probe_chat(&model_name, &router, started).await,
                (None, Some(model_name)) => probe_embeddings(&model_name, &router, started).await,
                (None, None) => match router.probe_provider(&name).await {
                    Ok(()) => {
                        test_success("模型列表请求成功", elapsed_ms(started), None, Some(name))
                    }
                    Err(error) => test_failure(safe_router_error(&error)),
                },
            }
        }
        "model" => {
            if name.is_empty() {
                return test_failure("缺少 name 参数");
            }
            if !router.models().contains_key(&name) {
                return test_failure(format!("未找到模型：{name}"));
            }
            if router.target_uses_embedding_role(&name) {
                probe_embeddings(&name, &router, started).await
            } else {
                probe_chat(&name, &router, started).await
            }
        }
        "pool" => {
            if name.is_empty() {
                return test_failure("缺少 name 参数");
            }
            match router.pools().get(&name) {
                None => test_failure(format!("未找到模型池：{name}")),
                Some(pool) if pool.members.is_empty() => {
                    test_failure(format!("模型池 {name} 为空"))
                }
                Some(_) => {
                    if router.target_uses_embedding_role(&name) {
                        probe_embeddings(&name, &router, started).await
                    } else {
                        probe_chat(&name, &router, started).await
                    }
                }
            }
        }
        "role" => {
            let Some(role) = Role::parse(&name) else {
                return test_failure(format!("未知角色：{name}"));
            };
            if let Err(error) = router.resolve_role(role) {
                return test_failure(safe_router_error(&error));
            }
            if role == Role::Embedding {
                let inputs = vec![TEST_EMBEDDING_TEXT.to_string()];
                match router.embeddings(role, &inputs).await {
                    Ok(result) => {
                        let dimension = result.vectors.first().map(|v| v.len()).unwrap_or(0);
                        test_success(
                            format!("嵌入连通测试成功（维度 {dimension}）"),
                            elapsed_ms(started),
                            Some(result.model),
                            Some(result.provider),
                        )
                    }
                    Err(error) => test_failure(safe_router_error(&error)),
                }
            } else {
                let options = ChatOptions {
                    system: TEST_SYSTEM_PROMPT,
                    user: TEST_USER_PROMPT,
                    temperature: None,
                    max_tokens: Some(TEST_MAX_TOKENS),
                    endpoint_style: EndpointStyle::OpenAiCompatible,
                    user_agent: Some("Baton/0.1"),
                };
                match router.chat(role, &options).await {
                    Ok(result) => test_success(
                        "模型连通测试成功",
                        elapsed_ms(started),
                        Some(result.model),
                        Some(result.provider),
                    ),
                    Err(error) => test_failure(safe_router_error(&error)),
                }
            }
        }
        "fingerprint" => {
            let service =
                FingerprintService::with_router(&cfg.fingerprint, Arc::new(cfg.effective_router()));
            match service.test_connection().await {
                Ok(detail) => test_success(
                    detail,
                    elapsed_ms(started),
                    cfg.fingerprint.model.clone(),
                    Some(cfg.fingerprint.mode.as_str().to_string()),
                ),
                Err((_status, message)) => test_failure(message),
            }
        }
        "search" => {
            let service = SearchService::new(&cfg.search);
            let outcome = service
                .search(&SearchRequest {
                    query: TEST_SEARCH_QUERY.to_string(),
                    share: SharePolicy::default(),
                })
                .await;
            match outcome.status {
                crate::types::ModuleStatus::Ok => test_success(
                    format!("搜索服务连接正常（{} 条结果）", outcome.results.len()),
                    elapsed_ms(started),
                    None,
                    Some(outcome.provider),
                ),
                crate::types::ModuleStatus::NoMatch => test_success(
                    "搜索服务连接正常（无结果）",
                    elapsed_ms(started),
                    None,
                    Some(outcome.provider),
                ),
                _ => test_failure(
                    outcome
                        .error
                        .unwrap_or_else(|| "搜索服务测试失败".to_string()),
                ),
            }
        }
        other => test_failure(format!("未知的测试目标：{other}")),
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialize_config_toml_preserves_unknown_fields_and_removes_legacy_tool_sections() {
        let cfg = AppConfig::default();
        let existing = r#"
[server]
bind = "127.0.0.1:9999"
custom_server_key = "keep-server"

[tool_settings]
disabled = ["old"]

[custom_tools.checksec]
title = "old"
"#;
        let text = serialize_config_toml(Some(existing), &cfg).expect("serialize");
        let value: toml::Value = toml::from_str(&text).expect("valid TOML");
        let root = value.as_table().expect("root table");
        assert_eq!(
            root["server"]["custom_server_key"].as_str(),
            Some("keep-server")
        );
        assert!(root.get("tool_settings").is_none());
        assert!(root.get("custom_tools").is_none());
        // Round-trip through a real config file + loader.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, &text).expect("write");
        let loaded = AppConfig::try_load(Some(path)).expect("load roundtrip");
        assert_eq!(loaded.bind, "127.0.0.1:8787");
    }

    #[tokio::test]
    async fn config_test_fingerprint_reports_local_kb_and_unconfigured() {
        let mut cfg = AppConfig::default();
        cfg.fingerprint.mode = FingerprintMode::Local;
        cfg.fingerprint.kb_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/knowledge.jsonl");
        let ok = run_config_test(
            &cfg,
            &ConfigTestRequest {
                target: "fingerprint".to_string(),
                name: Some("fingerprint".to_string()),
            },
        )
        .await;
        assert_eq!(ok["ok"], true, "fingerprint local test failed: {ok}");
        assert!(ok["detail"].as_str().unwrap_or_default().contains("知识库"));

        cfg.fingerprint.mode = FingerprintMode::Unconfigured;
        let fail = run_config_test(
            &cfg,
            &ConfigTestRequest {
                target: "fingerprint".to_string(),
                name: Some("fingerprint".to_string()),
            },
        )
        .await;
        assert_eq!(fail["ok"], false);
        assert!(fail["error"]
            .as_str()
            .unwrap_or_default()
            .contains("未配置"));
    }

    #[test]
    fn validate_rejects_secret_pasted_into_api_key_env() {
        let mut cfg = AppConfig::default();
        cfg.search.api_key_env = Some("sk-pasted-key-not-env".to_string());
        let error = validate_updated_config(&cfg).expect_err("must reject raw key in env field");
        assert!(error.contains("环境变量名"), "{error}");
        cfg.search.api_key_env = Some("DEEPSEEK_API_KEY".to_string());
        assert!(validate_updated_config(&cfg).is_ok());
        cfg.fingerprint.api_key_env = Some("sk-embed-key".to_string());
        let error = validate_updated_config(&cfg).expect_err("must reject raw key");
        assert!(error.contains("环境变量名"), "{error}");
    }

    #[test]
    fn validate_and_update_reject_invalid_optional_service_base_urls() {
        let mut cfg = AppConfig::default();
        cfg.search.base_url = Some("not-a-url".to_string());
        let error = validate_updated_config(&cfg).expect_err("invalid search url");
        assert!(error.contains("search.base_url"), "{error}");
        cfg.search.base_url = Some("https://search.example.invalid".to_string());
        validate_updated_config(&cfg).expect("valid search url");
        cfg.search.base_url = None;
        validate_updated_config(&cfg).expect("null search url allowed");

        let mut cfg = AppConfig::default();
        cfg.fingerprint.base_url = Some("ftp://embed.example.invalid".to_string());
        let error = validate_updated_config(&cfg).expect_err("invalid fingerprint url");
        assert!(error.contains("fingerprint.base_url"), "{error}");
        cfg.fingerprint.base_url = Some("http://127.0.0.1:9000/v1".to_string());
        validate_updated_config(&cfg).expect("valid fingerprint url");
        cfg.fingerprint.base_url = Some(String::new());
        validate_updated_config(&cfg).expect("empty fingerprint url allowed");

        let base = AppConfig::default();
        for (payload, needle) in [
            (
                json!({"search": {"base_url": "file:///etc/passwd"}}),
                "search.base_url",
            ),
            (
                json!({"fingerprint": {"base_url": "not a url"}}),
                "fingerprint.base_url",
            ),
        ] {
            let update = update_from_json(payload);
            let error = build_updated_config(&base, update).expect_err("invalid URL update");
            assert!(error.contains(needle), "{needle}: {error}");
        }
        let update = update_from_json(json!({
            "search": {"base_url": null},
            "fingerprint": {"base_url": null}
        }));
        build_updated_config(&base, update).expect("null base URLs allowed");
    }

    #[test]
    fn search_max_results_update_syncs_count_when_count_omitted() {
        let base = AppConfig::default();
        assert_eq!(base.search.max_results, 6);
        assert_eq!(base.search.count, 6);

        let update = update_from_json(json!({"search": {"max_results": 12}}));
        let next = build_updated_config(&base, update).expect("update max_results");
        assert_eq!(next.search.max_results, 12);
        assert_eq!(
            next.search.count, 12,
            "count follows max_results.clamp(1, 50) when omitted"
        );

        let update = update_from_json(json!({"search": {"max_results": 5, "count": 3}}));
        let next = build_updated_config(&base, update).expect("explicit count");
        assert_eq!(next.search.max_results, 5);
        assert_eq!(next.search.count, 3);
    }

    #[test]
    fn fingerprint_view_returns_api_key_env_and_masks_secret() {
        let mut cfg = AppConfig::default();
        cfg.fingerprint.mode = FingerprintMode::Embedding;
        cfg.fingerprint.base_url = Some("http://127.0.0.1:9000/v1".to_string());
        cfg.fingerprint.model = Some("embed-model".to_string());
        cfg.fingerprint.api_key = Some("sk-secret-fp-value".to_string());
        cfg.fingerprint.api_key_env = Some("FP_KEY_ENV".to_string());
        let view = build_view(&cfg, false);
        assert_eq!(view.fingerprint.api_key_env.as_deref(), Some("FP_KEY_ENV"));
        assert!(view.fingerprint.api_key_configured);
        let serialized = serde_json::to_string(&view).expect("serialize view");
        assert!(!serialized.contains("sk-secret-fp-value"));

        cfg.fingerprint.api_key_env = Some("   ".to_string());
        let view = build_view(&cfg, false);
        assert_eq!(view.fingerprint.api_key_env, None);
    }

    fn update_from_json(value: Value) -> ConfigUpdate {
        serde_json::from_value(value).expect("ConfigUpdate")
    }

    fn base_model_config() -> AppConfig {
        let update = update_from_json(json!({
            "providers": {
                "p1": {
                    "base_url": "http://127.0.0.1:1234/v1",
                    "timeout_secs": 30
                }
            },
            "models": {
                "m1": {
                    "provider": "p1",
                    "model": "chat-model",
                    "max_tokens": 2048,
                    "context_length": 8000,
                    "reasoning_effort": " HIGH "
                }
            }
        }));
        build_updated_config(&AppConfig::default(), update).expect("build config")
    }

    #[test]
    fn model_options_update_roundtrip_through_view_and_toml() {
        let cfg = base_model_config();
        let model = cfg.models.get("m1").expect("model");
        assert_eq!(model.max_tokens, Some(2048));
        assert_eq!(model.context_length, Some(8000));
        assert_eq!(model.reasoning_effort.as_deref(), Some("high"));

        let view = build_view(&cfg, false);
        let view_model = view
            .models
            .iter()
            .find(|model| model.name == "m1")
            .expect("model view");
        assert_eq!(view_model.max_tokens, Some(2048));
        assert_eq!(view_model.context_length, Some(8000));
        assert_eq!(view_model.reasoning_effort.as_deref(), Some("high"));

        let text = serialize_config_toml(None, &cfg).expect("serialize");
        let root: toml::Value = toml::from_str(&text).expect("valid TOML");
        assert_eq!(root["models"]["m1"]["max_tokens"].as_integer(), Some(2048));
        assert_eq!(
            root["models"]["m1"]["context_length"].as_integer(),
            Some(8000)
        );
        assert_eq!(
            root["models"]["m1"]["reasoning_effort"].as_str(),
            Some("high")
        );

        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, &text).expect("write config");
        let loaded = AppConfig::try_load(Some(path)).expect("reload config");
        let loaded_model = loaded.models.get("m1").expect("loaded model");
        assert_eq!(loaded_model.max_tokens, Some(2048));
        assert_eq!(loaded_model.context_length, Some(8000));
        assert_eq!(loaded_model.reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn model_options_null_clears_fields_and_removes_toml_keys() {
        let cfg = base_model_config();
        let update = update_from_json(json!({
            "models": {
                "m1": {
                    "context_length": null,
                    "reasoning_effort": null,
                    "max_tokens": null
                }
            }
        }));
        let next = build_updated_config(&cfg, update).expect("clear update");
        let model = next.models.get("m1").expect("model");
        assert_eq!(model.max_tokens, None);
        assert_eq!(model.context_length, None);
        assert_eq!(model.reasoning_effort, None);
        assert_eq!(model.provider, "p1");
        assert_eq!(model.model, "chat-model");

        let view = build_view(&next, false);
        let view_model = view
            .models
            .iter()
            .find(|model| model.name == "m1")
            .expect("model view");
        assert_eq!(view_model.max_tokens, None);
        assert_eq!(view_model.context_length, None);
        assert_eq!(view_model.reasoning_effort, None);

        let text = serialize_config_toml(None, &next).expect("serialize");
        let root: toml::Value = toml::from_str(&text).expect("valid TOML");
        let entry = root["models"]["m1"].as_table().expect("model table");
        assert!(!entry.contains_key("max_tokens"));
        assert!(!entry.contains_key("context_length"));
        assert!(!entry.contains_key("reasoning_effort"));
    }

    #[test]
    fn model_reasoning_effort_aliases_normalize_or_clear() {
        let cfg = base_model_config();
        for (input, expected) in [
            (json!(" Off "), Some("none")),
            (json!("NONE"), Some("none")),
            (json!("auto"), None),
            (json!("default"), None),
            (json!(""), None),
            (json!(null), None),
        ] {
            let update = update_from_json(json!({"models": {"m1": {"reasoning_effort": input}}}));
            let next = build_updated_config(&cfg, update).expect("valid update");
            let model = next.models.get("m1").expect("model");
            assert_eq!(model.reasoning_effort.as_deref(), expected);
        }
    }

    #[test]
    fn model_options_input_validation_rejects_invalid_values() {
        let cfg = base_model_config();
        let cases = [
            (
                json!({"models": {"m1": {"context_length": 0}}}),
                "models.m1.context_length 必须大于 0",
            ),
            (
                json!({"models": {"m1": {"context_length": 10_000_001}}}),
                "models.m1.context_length 不能超过 10000000",
            ),
            (
                json!({"models": {"m1": {"max_tokens": 0}}}),
                "models.m1.max_tokens 必须大于 0",
            ),
            (
                json!({"models": {"m1": {"max_tokens": 1_000_001}}}),
                "models.m1.max_tokens 不能超过 1000000",
            ),
            (
                json!({"models": {"m1": {"reasoning_effort": "extreme"}}}),
                "models.m1.reasoning_effort 必须是 none/minimal/low/medium/high 之一",
            ),
        ];
        for (payload, needle) in cases {
            let update = update_from_json(payload);
            let error = build_updated_config(&cfg, update).expect_err("invalid update");
            assert!(error.contains(needle), "{needle}: {error}");
        }

        let mut invalid = cfg.clone();
        invalid.models.get_mut("m1").expect("model").context_length = Some(0);
        let error = validate_updated_config(&invalid).expect_err("validate context_length");
        assert!(
            error.contains("models.m1.context_length 必须大于 0"),
            "{error}"
        );
        {
            let model = invalid.models.get_mut("m1").expect("model");
            model.context_length = Some(8000);
            model.reasoning_effort = Some("extreme".to_string());
        }
        let error = validate_updated_config(&invalid).expect_err("validate reasoning_effort");
        assert!(
            error.contains("models.m1.reasoning_effort 必须是"),
            "{error}"
        );
    }
}
