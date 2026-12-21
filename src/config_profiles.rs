//! Model configuration profiles: named snapshots of the model catalog
//! (providers / models / pools / roles) that can be saved, listed, updated,
//! deleted and applied to the live configuration.
//!
//! Profiles are persisted separately from `config.toml` in
//! `model_profiles.toml` next to the main config file (or the path named by
//! `BATON_MODEL_PROFILES_CONFIG`). The file is written atomically with mode
//! `0600` because it stores provider API keys. Secrets are never returned by
//! the HTTP API or included in error messages.

use crate::config::{
    normalize_reasoning_effort, AppConfig, ModelConfig, PoolConfig, ProviderConfig, ProviderKind,
    Role, RoleConfig,
};
use crate::config_api::{self, ConfigUpdate};
use crate::engine::AppState;
use crate::error::{AppError, AppResult};
use crate::util::now_rfc3339;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub const MODEL_PROFILES_CONFIG_ENV: &str = "BATON_MODEL_PROFILES_CONFIG";
pub const MODEL_PROFILES_FILE_NAME: &str = "model_profiles.toml";
pub const MAX_PROFILES: usize = 50;
pub const MAX_PROFILE_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PROFILE_NAME_CHARS: usize = 64;
pub const MAX_PROFILE_DESCRIPTION_CHARS: usize = 500;

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_TEMPERATURE: f64 = 0.1;

static STORE_LOCK: Mutex<()> = Mutex::new(());

fn lock_store() -> MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|error| error.into_inner())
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

/// Path of `model_profiles.toml`: derived from the effective main config path
/// unless `BATON_MODEL_PROFILES_CONFIG` is set to a non-empty path.
pub fn model_profiles_path(config: &AppConfig) -> PathBuf {
    if let Ok(raw) = std::env::var(MODEL_PROFILES_CONFIG_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return absolutize(PathBuf::from(trimmed));
        }
    }
    config
        .config_file_path()
        .with_file_name(MODEL_PROFILES_FILE_NAME)
}

fn opt_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_effort_or_raw(value: Option<&str>) -> Option<String> {
    let trimmed = value.map(str::trim).filter(|value| !value.is_empty())?;
    match normalize_reasoning_effort(Some(trimmed)) {
        Ok(normalized) => normalized,
        Err(_) => Some(trimmed.to_string()),
    }
}

fn invalid_profile_name(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_profile_name", message)
}

fn invalid_profile(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_profile", message)
}

fn invalid_request(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_profile_request", message)
}

fn store_error(message: impl Into<String>) -> AppError {
    AppError::new(500, "profile_store_error", message)
}

// ---------------------------------------------------------------------------
// Stored schema (TOML)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct ProfileProvider {
    kind: String,
    base_url: String,
    api_key: Option<String>,
    api_key_env: Option<String>,
    timeout_secs: u64,
}

impl Default for ProfileProvider {
    fn default() -> Self {
        Self {
            kind: ProviderKind::OpenAiCompatible.as_str().to_string(),
            base_url: String::new(),
            api_key: None,
            api_key_env: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

fn normalized_provider_kind(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ProviderKind::OpenAiCompatible.as_str().to_string();
    }
    match ProviderKind::parse(trimmed) {
        Some(kind) => kind.as_str().to_string(),
        None => trimmed.to_ascii_lowercase(),
    }
}

impl ProfileProvider {
    fn normalized(&self) -> Self {
        Self {
            kind: normalized_provider_kind(&self.kind),
            base_url: self.base_url.trim().to_string(),
            api_key: opt_non_empty(self.api_key.as_deref()),
            api_key_env: opt_non_empty(self.api_key_env.as_deref()),
            timeout_secs: self.timeout_secs,
        }
    }
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(default)]
struct ProfileModel {
    provider: String,
    model: String,
    temperature: f64,
    max_tokens: Option<u64>,
    context_length: Option<u64>,
    reasoning_effort: Option<String>,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
    timeout_secs: u64,
}

impl Default for ProfileModel {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            temperature: DEFAULT_TEMPERATURE,
            max_tokens: None,
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl ProfileModel {
    fn normalized(&self) -> Self {
        Self {
            provider: self.provider.trim().to_string(),
            model: self.model.trim().to_string(),
            temperature: self.temperature,
            max_tokens: self.max_tokens,
            context_length: self.context_length,
            reasoning_effort: normalize_effort_or_raw(self.reasoning_effort.as_deref()),
            input_cost_per_1k: self.input_cost_per_1k,
            output_cost_per_1k: self.output_cost_per_1k,
            timeout_secs: self.timeout_secs,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct ProfilePool {
    members: Vec<String>,
}

impl ProfilePool {
    fn normalized(&self) -> Self {
        Self {
            members: self.members.iter().map(|m| m.trim().to_string()).collect(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct ProfileRoles {
    workflow_main: Option<String>,
    exploration: Option<String>,
    dialogue_organizer: Option<String>,
    dialogue_reasoning: Option<String>,
    embedding: Option<String>,
}

impl ProfileRoles {
    fn from_config(roles: &RoleConfig) -> Self {
        Self {
            workflow_main: roles.get(Role::WorkflowMain).map(str::to_string),
            exploration: roles.get(Role::Exploration).map(str::to_string),
            dialogue_organizer: roles.get(Role::DialogueOrganizer).map(str::to_string),
            dialogue_reasoning: roles.get(Role::DialogueReasoning).map(str::to_string),
            embedding: roles.get(Role::Embedding).map(str::to_string),
        }
    }

    fn to_role_config(&self) -> RoleConfig {
        RoleConfig {
            workflow_main: opt_non_empty(self.workflow_main.as_deref()),
            exploration: opt_non_empty(self.exploration.as_deref()),
            dialogue_organizer: opt_non_empty(self.dialogue_organizer.as_deref()),
            dialogue_reasoning: opt_non_empty(self.dialogue_reasoning.as_deref()),
            embedding: opt_non_empty(self.embedding.as_deref()),
        }
    }
}

#[derive(Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
struct ModelProfile {
    description: String,
    created_at: String,
    updated_at: String,
    providers: BTreeMap<String, ProfileProvider>,
    models: BTreeMap<String, ProfileModel>,
    pools: BTreeMap<String, ProfilePool>,
    roles: ProfileRoles,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct ProfileFile {
    profiles: BTreeMap<String, ModelProfile>,
}

// ---------------------------------------------------------------------------
// Catalog conversion and validation
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct ProfileCatalog {
    providers: BTreeMap<String, ProfileProvider>,
    models: BTreeMap<String, ProfileModel>,
    pools: BTreeMap<String, ProfilePool>,
    roles: ProfileRoles,
}

impl ProfileCatalog {
    fn from_config(cfg: &AppConfig) -> Self {
        let router = cfg.effective_router();
        let providers = router
            .providers()
            .iter()
            .map(|(name, provider)| {
                (
                    name.clone(),
                    ProfileProvider {
                        kind: provider.kind.as_str().to_string(),
                        base_url: provider.base_url.clone(),
                        api_key: opt_non_empty(provider.api_key.as_deref()),
                        api_key_env: opt_non_empty(provider.api_key_env.as_deref()),
                        timeout_secs: provider.timeout_secs,
                    }
                    .normalized(),
                )
            })
            .collect();
        let models = router
            .models()
            .iter()
            .map(|(name, model)| {
                (
                    name.clone(),
                    ProfileModel {
                        provider: model.provider.clone(),
                        model: model.model.clone(),
                        temperature: model.temperature,
                        max_tokens: model.max_tokens,
                        context_length: model.context_length,
                        reasoning_effort: model.reasoning_effort.clone(),
                        input_cost_per_1k: model.input_cost_per_1k,
                        output_cost_per_1k: model.output_cost_per_1k,
                        timeout_secs: model.timeout_secs,
                    }
                    .normalized(),
                )
            })
            .collect();
        let pools = router
            .pools()
            .iter()
            .map(|(name, pool)| {
                (
                    name.clone(),
                    ProfilePool {
                        members: pool.members.clone(),
                    }
                    .normalized(),
                )
            })
            .collect();
        Self {
            providers,
            models,
            pools,
            roles: ProfileRoles::from_config(router.roles()),
        }
    }

    fn from_profile(profile: &ModelProfile) -> Self {
        Self {
            providers: profile
                .providers
                .iter()
                .map(|(name, provider)| (name.clone(), provider.normalized()))
                .collect(),
            models: profile
                .models
                .iter()
                .map(|(name, model)| (name.clone(), model.normalized()))
                .collect(),
            pools: profile
                .pools
                .iter()
                .map(|(name, pool)| (name.clone(), pool.normalized()))
                .collect(),
            roles: ProfileRoles::from_config(&profile.roles.to_role_config()),
        }
    }

    fn apply_to(&self, cfg: &mut AppConfig) -> Result<(), String> {
        let mut providers = BTreeMap::new();
        for (name, provider) in &self.providers {
            if name.trim().is_empty() {
                return Err("provider 名称不能为空".to_string());
            }
            let kind = ProviderKind::parse(&provider.kind)
                .ok_or_else(|| format!("providers.{name}.kind 非法：{}", provider.kind))?;
            providers.insert(
                name.clone(),
                ProviderConfig {
                    kind,
                    base_url: provider.base_url.trim().to_string(),
                    api_key: opt_non_empty(provider.api_key.as_deref()),
                    api_key_env: opt_non_empty(provider.api_key_env.as_deref()),
                    timeout_secs: provider.timeout_secs,
                },
            );
        }

        let mut models = BTreeMap::new();
        for (name, model) in &self.models {
            if name.trim().is_empty() {
                return Err("model 名称不能为空".to_string());
            }
            if !model.temperature.is_finite() {
                return Err(format!("models.{name}.temperature 不是有限数值"));
            }
            if !model.input_cost_per_1k.is_finite() || model.input_cost_per_1k < 0.0 {
                return Err(format!(
                    "models.{name}.input_cost_per_1k 必须是非负有限数值"
                ));
            }
            if !model.output_cost_per_1k.is_finite() || model.output_cost_per_1k < 0.0 {
                return Err(format!(
                    "models.{name}.output_cost_per_1k 必须是非负有限数值"
                ));
            }
            let reasoning_effort = match model.reasoning_effort.as_deref() {
                None => None,
                Some(value) => normalize_reasoning_effort(Some(value))
                    .map_err(|message| format!("models.{name}.reasoning_effort {message}"))?,
            };
            models.insert(
                name.clone(),
                ModelConfig {
                    provider: model.provider.trim().to_string(),
                    model: model.model.trim().to_string(),
                    temperature: model.temperature,
                    max_tokens: model.max_tokens,
                    context_length: model.context_length,
                    reasoning_effort,
                    input_cost_per_1k: model.input_cost_per_1k,
                    output_cost_per_1k: model.output_cost_per_1k,
                    timeout_secs: model.timeout_secs,
                },
            );
        }

        let mut pools = BTreeMap::new();
        for (name, pool) in &self.pools {
            if name.trim().is_empty() {
                return Err("pool 名称不能为空".to_string());
            }
            pools.insert(
                name.clone(),
                PoolConfig {
                    members: pool.members.iter().map(|m| m.trim().to_string()).collect(),
                },
            );
        }

        cfg.providers = providers;
        cfg.models = models;
        cfg.pools = pools;
        cfg.roles = self.roles.to_role_config();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Name / description validation
// ---------------------------------------------------------------------------

fn validate_profile_name(raw: &str) -> AppResult<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(invalid_profile_name("方案名称不能为空"));
    }
    if name.chars().count() > MAX_PROFILE_NAME_CHARS {
        return Err(invalid_profile_name(format!(
            "方案名称不能超过 {MAX_PROFILE_NAME_CHARS} 个字符"
        )));
    }
    if name.chars().any(char::is_control)
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
    {
        return Err(invalid_profile_name("方案名称不能包含控制字符、斜杠或 .."));
    }
    Ok(name.to_string())
}

fn validate_description(raw: &str) -> AppResult<String> {
    if raw.chars().count() > MAX_PROFILE_DESCRIPTION_CHARS {
        return Err(invalid_profile(format!(
            "方案描述不能超过 {MAX_PROFILE_DESCRIPTION_CHARS} 个字符"
        )));
    }
    Ok(raw.trim().to_string())
}

fn path_profile_name(path: Result<Path<String>, PathRejection>) -> AppResult<String> {
    let Path(name) = path.map_err(|_| invalid_request("方案名称路径参数无效"))?;
    validate_profile_name(&name)
}

// ---------------------------------------------------------------------------
// Persistence (atomic, 0600, size-limited)
// ---------------------------------------------------------------------------

fn validate_stored_profile(name: &str, profile: &ModelProfile, path: &FsPath) -> AppResult<()> {
    let canonical = validate_profile_name(name).map_err(|_| {
        store_error(format!(
            "模型配置方案文件中包含非法的方案名称（{}）",
            path.display()
        ))
    })?;
    if canonical != name {
        return Err(store_error(format!(
            "模型配置方案文件中的方案名称不能包含首尾空白（{}）",
            path.display()
        )));
    }
    if profile.description.chars().count() > MAX_PROFILE_DESCRIPTION_CHARS {
        return Err(store_error(format!(
            "模型配置方案文件中的方案描述超过 {MAX_PROFILE_DESCRIPTION_CHARS} 个字符（{}）",
            path.display()
        )));
    }
    Ok(())
}

fn load_store(path: &FsPath) -> AppResult<ProfileFile> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > MAX_PROFILE_FILE_BYTES as u64 => {
            return Err(store_error(format!(
                "模型配置方案文件超过 {MAX_PROFILE_FILE_BYTES} 字节上限（{}）",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfileFile::default());
        }
        Err(error) => {
            return Err(store_error(format!(
                "无法读取模型配置方案文件（{}）：{error}",
                path.display()
            )))
        }
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProfileFile::default());
        }
        Err(error) => {
            return Err(store_error(format!(
                "无法读取模型配置方案文件（{}）：{error}",
                path.display()
            )))
        }
    };
    if bytes.len() > MAX_PROFILE_FILE_BYTES {
        return Err(store_error(format!(
            "模型配置方案文件超过 {MAX_PROFILE_FILE_BYTES} 字节上限（{}）",
            path.display()
        )));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        store_error(format!(
            "模型配置方案文件不是有效的 UTF-8 文本（{}）",
            path.display()
        ))
    })?;
    if text.trim().is_empty() {
        return Ok(ProfileFile::default());
    }
    let file: ProfileFile = toml::from_str(&text).map_err(|_| {
        store_error(format!(
            "模型配置方案文件格式非法：无法解析 TOML（{}）",
            path.display()
        ))
    })?;
    for (name, profile) in &file.profiles {
        validate_stored_profile(name, profile, path)?;
    }
    Ok(file)
}

fn toml_int(value: u64) -> toml::Value {
    toml::Value::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

fn insert_string(table: &mut toml::Table, key: &str, value: &str) {
    table.insert(key.to_string(), toml::Value::String(value.to_string()));
}

fn serialize_store(store: &ProfileFile) -> Result<String, String> {
    if store.profiles.is_empty() {
        return Ok("[profiles]\n".to_string());
    }
    let mut root = toml::Table::new();
    let mut profiles = toml::Table::new();
    for (name, profile) in &store.profiles {
        let mut entry = toml::Table::new();
        insert_string(&mut entry, "description", &profile.description);
        insert_string(&mut entry, "created_at", &profile.created_at);
        insert_string(&mut entry, "updated_at", &profile.updated_at);

        let mut providers = toml::Table::new();
        for (provider_name, provider) in &profile.providers {
            let mut entry = toml::Table::new();
            insert_string(
                &mut entry,
                "kind",
                &normalized_provider_kind(&provider.kind),
            );
            insert_string(&mut entry, "base_url", &provider.base_url);
            if let Some(api_key) = opt_non_empty(provider.api_key.as_deref()) {
                insert_string(&mut entry, "api_key", &api_key);
            }
            if let Some(api_key_env) = opt_non_empty(provider.api_key_env.as_deref()) {
                insert_string(&mut entry, "api_key_env", &api_key_env);
            }
            entry.insert("timeout_secs".to_string(), toml_int(provider.timeout_secs));
            providers.insert(provider_name.clone(), toml::Value::Table(entry));
        }
        entry.insert("providers".to_string(), toml::Value::Table(providers));

        let mut models = toml::Table::new();
        for (model_name, model) in &profile.models {
            let mut entry = toml::Table::new();
            insert_string(&mut entry, "provider", &model.provider);
            insert_string(&mut entry, "model", &model.model);
            entry.insert(
                "temperature".to_string(),
                toml::Value::Float(model.temperature),
            );
            if let Some(max_tokens) = model.max_tokens {
                entry.insert("max_tokens".to_string(), toml_int(max_tokens));
            }
            if let Some(context_length) = model.context_length {
                entry.insert("context_length".to_string(), toml_int(context_length));
            }
            if let Some(effort) = opt_non_empty(model.reasoning_effort.as_deref()) {
                insert_string(&mut entry, "reasoning_effort", &effort);
            }
            entry.insert(
                "input_cost_per_1k".to_string(),
                toml::Value::Float(model.input_cost_per_1k),
            );
            entry.insert(
                "output_cost_per_1k".to_string(),
                toml::Value::Float(model.output_cost_per_1k),
            );
            entry.insert("timeout_secs".to_string(), toml_int(model.timeout_secs));
            models.insert(model_name.clone(), toml::Value::Table(entry));
        }
        entry.insert("models".to_string(), toml::Value::Table(models));

        let mut pools = toml::Table::new();
        for (pool_name, pool) in &profile.pools {
            let mut entry = toml::Table::new();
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
            pools.insert(pool_name.clone(), toml::Value::Table(entry));
        }
        entry.insert("pools".to_string(), toml::Value::Table(pools));

        let mut roles = toml::Table::new();
        for (key, value) in [
            ("workflow_main", &profile.roles.workflow_main),
            ("exploration", &profile.roles.exploration),
            ("dialogue_organizer", &profile.roles.dialogue_organizer),
            ("dialogue_reasoning", &profile.roles.dialogue_reasoning),
            ("embedding", &profile.roles.embedding),
        ] {
            if let Some(value) = opt_non_empty(value.as_deref()) {
                insert_string(&mut roles, key, &value);
            }
        }
        entry.insert("roles".to_string(), toml::Value::Table(roles));

        profiles.insert(name.clone(), toml::Value::Table(entry));
    }
    root.insert("profiles".to_string(), toml::Value::Table(profiles));
    toml::to_string_pretty(&root).map_err(|_| "序列化模型配置方案失败".to_string())
}

fn atomic_write(path: &FsPath, data: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| FsPath::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("无法创建模型配置方案目录（{}）：{error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(MODEL_PROFILES_FILE_NAME);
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
    result.map_err(|error| format!("写入模型配置方案文件失败（{}）：{error}", path.display()))
}

fn write_store(path: &FsPath, store: &ProfileFile) -> AppResult<()> {
    let text = serialize_store(store).map_err(store_error)?;
    if text.len() > MAX_PROFILE_FILE_BYTES {
        return Err(invalid_profile(format!(
            "模型配置方案数据超过 {MAX_PROFILE_FILE_BYTES} 字节上限"
        )));
    }
    atomic_write(path, text.as_bytes()).map_err(store_error)
}

// ---------------------------------------------------------------------------
// API views
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct ProfileRolesView {
    pub workflow_main: Option<String>,
    pub exploration: Option<String>,
    pub dialogue_organizer: Option<String>,
    pub dialogue_reasoning: Option<String>,
    pub embedding: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileMetadata {
    pub name: String,
    pub description: String,
    pub active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub provider_count: usize,
    pub model_count: usize,
    pub pool_count: usize,
    pub provider_names: Vec<String>,
    pub model_names: Vec<String>,
    pub pool_names: Vec<String>,
    pub roles: ProfileRolesView,
}

fn metadata_for(
    name: &str,
    profile: &ModelProfile,
    current_catalog: &ProfileCatalog,
) -> ProfileMetadata {
    let active = ProfileCatalog::from_profile(profile) == *current_catalog;
    ProfileMetadata {
        name: name.to_string(),
        description: profile.description.clone(),
        active,
        created_at: profile.created_at.clone(),
        updated_at: profile.updated_at.clone(),
        provider_count: profile.providers.len(),
        model_count: profile.models.len(),
        pool_count: profile.pools.len(),
        provider_names: profile.providers.keys().cloned().collect(),
        model_names: profile.models.keys().cloned().collect(),
        pool_names: profile.pools.keys().cloned().collect(),
        roles: ProfileRolesView {
            workflow_main: opt_non_empty(profile.roles.workflow_main.as_deref()),
            exploration: opt_non_empty(profile.roles.exploration.as_deref()),
            dialogue_organizer: opt_non_empty(profile.roles.dialogue_organizer.as_deref()),
            dialogue_reasoning: opt_non_empty(profile.roles.dialogue_reasoning.as_deref()),
            embedding: opt_non_empty(profile.roles.embedding.as_deref()),
        },
    }
}

// ---------------------------------------------------------------------------
// Request payloads
// ---------------------------------------------------------------------------

fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn parse_json<T: DeserializeOwned>(payload: Result<Json<T>, JsonRejection>) -> AppResult<T> {
    match payload {
        Ok(Json(value)) => Ok(value),
        Err(_) => Err(invalid_request("请求 JSON 无效或字段类型错误")),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CreateProfileRequest {
    name: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    description: Option<Option<String>>,
    overwrite: bool,
    config: Option<ConfigUpdate>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct UpdateProfileRequest {
    #[serde(default, deserialize_with = "double_option")]
    description: Option<Option<String>>,
    config: Option<ConfigUpdate>,
    from_current: Option<bool>,
}

fn description_update(value: Option<Option<String>>) -> AppResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(None) => Ok(Some(String::new())),
        Some(Some(text)) => validate_description(&text).map(Some),
    }
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

/// `GET /api/config/profiles`
pub async fn list_profiles(State(state): State<Arc<AppState>>) -> AppResult<Json<Value>> {
    let current = state.config_runtime.effective_snapshot();
    let path = model_profiles_path(&current);
    let store = {
        let _guard = lock_store();
        load_store(&path)?
    };
    let current_catalog = ProfileCatalog::from_config(&current);
    let profiles: Vec<ProfileMetadata> = store
        .profiles
        .iter()
        .map(|(name, profile)| metadata_for(name, profile, &current_catalog))
        .collect();
    Ok(Json(json!({
        "count": profiles.len(),
        "profiles": profiles,
    })))
}

/// `POST /api/config/profiles`
pub async fn create_profile(
    State(state): State<Arc<AppState>>,
    payload: Result<Json<CreateProfileRequest>, JsonRejection>,
) -> AppResult<Response> {
    let request = parse_json(payload)?;
    let name = validate_profile_name(request.name.as_deref().unwrap_or(""))?;
    let description_update = description_update(request.description)?;
    let current = state.config_runtime.effective_snapshot();
    let path = model_profiles_path(&current);
    let (created, overwritten, profile) = {
        let _guard = lock_store();
        let mut store = load_store(&path)?;
        let exists = store.profiles.contains_key(&name);
        if exists && !request.overwrite {
            return Err(AppError::conflict(
                "profile_exists",
                format!("模型配置方案已存在：{name}"),
            ));
        }
        if !exists && store.profiles.len() >= MAX_PROFILES {
            return Err(AppError::bad_request(
                "profile_too_many",
                format!("模型配置方案数量已达上限 {MAX_PROFILES}"),
            ));
        }
        let catalog = match request.config {
            Some(update) => {
                let next =
                    config_api::build_updated_config(&current, update).map_err(invalid_profile)?;
                ProfileCatalog::from_config(&next)
            }
            None => ProfileCatalog::from_config(&current),
        };
        let now = now_rfc3339();
        let result = if exists {
            let entry = store
                .profiles
                .get_mut(&name)
                .expect("profile existence checked");
            if let Some(description) = description_update {
                entry.description = description;
            }
            entry.updated_at = now;
            entry.providers = catalog.providers;
            entry.models = catalog.models;
            entry.pools = catalog.pools;
            entry.roles = catalog.roles;
            (false, true, entry.clone())
        } else {
            let profile = ModelProfile {
                description: description_update.unwrap_or_default(),
                created_at: now.clone(),
                updated_at: now,
                providers: catalog.providers,
                models: catalog.models,
                pools: catalog.pools,
                roles: catalog.roles,
            };
            store.profiles.insert(name.clone(), profile.clone());
            (true, false, profile)
        };
        write_store(&path, &store)?;
        result
    };
    let current_after = state.config_runtime.effective_snapshot();
    let current_catalog = ProfileCatalog::from_config(&current_after);
    let metadata = metadata_for(&name, &profile, &current_catalog);
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(json!({
            "ok": true,
            "created": created,
            "overwritten": overwritten,
            "profile": metadata,
        })),
    )
        .into_response())
}

/// `PUT /api/config/profiles/{name}`
pub async fn update_profile(
    State(state): State<Arc<AppState>>,
    path_param: Result<Path<String>, PathRejection>,
    payload: Result<Json<UpdateProfileRequest>, JsonRejection>,
) -> AppResult<Json<Value>> {
    let name = path_profile_name(path_param)?;
    let request = parse_json(payload)?;
    let description_update = description_update(request.description)?;
    let has_config = request.config.is_some();
    let from_current = request.from_current == Some(true);
    if description_update.is_none() && !has_config && !from_current {
        return Err(invalid_request(
            "至少提供 description、config 或 from_current:true 之一",
        ));
    }
    let current = state.config_runtime.effective_snapshot();
    let path = model_profiles_path(&current);
    let catalog_update = if let Some(update) = request.config {
        Some(
            config_api::build_updated_config(&current, update)
                .map_err(invalid_profile)
                .map(|next| ProfileCatalog::from_config(&next))?,
        )
    } else if from_current {
        Some(ProfileCatalog::from_config(&current))
    } else {
        None
    };
    let profile = {
        let _guard = lock_store();
        let mut store = load_store(&path)?;
        let entry = store.profiles.get_mut(&name).ok_or_else(|| {
            AppError::not_found("profile_not_found", format!("未找到模型配置方案：{name}"))
        })?;
        if let Some(description) = description_update {
            entry.description = description;
        }
        if let Some(catalog) = catalog_update {
            entry.providers = catalog.providers;
            entry.models = catalog.models;
            entry.pools = catalog.pools;
            entry.roles = catalog.roles;
        }
        entry.updated_at = now_rfc3339();
        let profile = entry.clone();
        write_store(&path, &store)?;
        profile
    };
    let current_after = state.config_runtime.effective_snapshot();
    let current_catalog = ProfileCatalog::from_config(&current_after);
    let metadata = metadata_for(&name, &profile, &current_catalog);
    Ok(Json(json!({
        "ok": true,
        "profile": metadata,
    })))
}

/// `DELETE /api/config/profiles/{name}`
pub async fn delete_profile(
    State(state): State<Arc<AppState>>,
    path_param: Result<Path<String>, PathRejection>,
) -> AppResult<Json<Value>> {
    let name = path_profile_name(path_param)?;
    let current = state.config_runtime.effective_snapshot();
    let path = model_profiles_path(&current);
    {
        let _guard = lock_store();
        let mut store = load_store(&path)?;
        if store.profiles.remove(&name).is_none() {
            return Err(AppError::not_found(
                "profile_not_found",
                format!("未找到模型配置方案：{name}"),
            ));
        }
        write_store(&path, &store)?;
    }
    Ok(Json(json!({
        "ok": true,
        "deleted": name,
    })))
}

/// `POST /api/config/profiles/{name}/apply`
pub async fn apply_profile(
    State(state): State<Arc<AppState>>,
    path_param: Result<Path<String>, PathRejection>,
) -> AppResult<Json<Value>> {
    let name = path_profile_name(path_param)?;
    let path_current = state.config_runtime.effective_snapshot();
    let path = model_profiles_path(&path_current);
    let profile = {
        let _guard = lock_store();
        load_store(&path)?
            .profiles
            .get(&name)
            .cloned()
            .ok_or_else(|| {
                AppError::not_found("profile_not_found", format!("未找到模型配置方案：{name}"))
            })?
    };
    let current = state.config_runtime.effective_snapshot();
    let mut next = current.clone();
    ProfileCatalog::from_profile(&profile)
        .apply_to(&mut next)
        .map_err(invalid_profile)?;
    config_api::validate_updated_config(&next).map_err(invalid_profile)?;
    next.legacy_endpoint_style = false;
    next.refresh_derived_views_from_catalog();
    let applied = config_api::apply_config_change(&state, next)?;
    let restart_required = state.config_runtime.restart_required();
    let view = config_api::build_view(&applied, restart_required);
    Ok(Json(json!({
        "ok": true,
        "applied": name,
        "config": view,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_name_validation_allows_unicode_and_rejects_traversal() {
        for valid in ["高速方案", "高速 方案", "dev-1.2", "a_b+c"] {
            assert_eq!(
                validate_profile_name(valid).expect("valid name"),
                valid.trim()
            );
        }
        for invalid in ["", "   ", "a/b", "a\\b", "..", "a..b", "bad\nname", "x\0y"] {
            let error = validate_profile_name(invalid).expect_err("invalid name");
            assert_eq!(error.code, "invalid_profile_name");
        }
        let long = "a".repeat(MAX_PROFILE_NAME_CHARS + 1);
        assert_eq!(
            validate_profile_name(&long).expect_err("too long").code,
            "invalid_profile_name"
        );
    }

    #[test]
    fn serialize_and_parse_store_roundtrip() {
        let mut profile = ModelProfile {
            description: "日常".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            ..ModelProfile::default()
        };
        profile.providers.insert(
            "cszx".to_string(),
            ProfileProvider {
                kind: ProviderKind::OpenAiCompatible.as_str().to_string(),
                base_url: "http://127.0.0.1:1234/v1".to_string(),
                api_key: Some("sk-secret".to_string()),
                api_key_env: Some("CSZX_API_KEY".to_string()),
                timeout_secs: 45,
            },
        );
        profile.models.insert(
            "m1".to_string(),
            ProfileModel {
                provider: "cszx".to_string(),
                model: "deepseek-v4.1-flash".to_string(),
                temperature: 0.2,
                max_tokens: Some(16384),
                context_length: Some(131072),
                reasoning_effort: Some("medium".to_string()),
                input_cost_per_1k: 0.5,
                output_cost_per_1k: 1.5,
                timeout_secs: 60,
            },
        );
        profile.pools.insert(
            "daily".to_string(),
            ProfilePool {
                members: vec!["m1".to_string()],
            },
        );
        profile.roles.workflow_main = Some("daily".to_string());
        let mut store = ProfileFile::default();
        store
            .profiles
            .insert("高速方案".to_string(), profile.clone());
        let text = serialize_store(&store).expect("serialize");
        let parsed: ProfileFile = toml::from_str(&text).expect("parse");
        let roundtrip = parsed.profiles.get("高速方案").expect("profile");
        assert_eq!(roundtrip.description, "日常");
        let provider = roundtrip.providers.get("cszx").expect("provider");
        assert_eq!(provider.api_key.as_deref(), Some("sk-secret"));
        assert_eq!(provider.timeout_secs, 45);
        let model = roundtrip.models.get("m1").expect("model");
        assert_eq!(model.max_tokens, Some(16384));
        assert_eq!(model.context_length, Some(131072));
        assert_eq!(model.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(roundtrip.roles.workflow_main.as_deref(), Some("daily"));
    }
}
