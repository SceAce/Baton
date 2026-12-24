//! F — Fingerprint module.
//!
//! Matches one material version against the local CTF knowledge base and returns
//! explainable candidate references. Three backends are supported:
//!
//! * `local` — deterministic keyword/phrase scoring over filename, probe
//!   metadata (`kind`) and (local-only) text content (`local-keyword`).
//! * `embedding` — OpenAI-compatible embeddings service
//!   (`embedding:<model>`). Outbound text is sanitized with
//!   [`crate::privacy::sanitize_text`] and raw attachment text is only included
//!   when the caller marked the material as shareable.
//! * `local_model` — local embedding endpoint for the query only, with a
//!   precomputed JSONL vector index (`local-model:<model>`). The local model may
//!   read unshared `local_text` but still sanitizes it before embedding.
//!
//! A normal "nothing relevant" result is `NoMatch` with an empty candidate
//! list. Configuration problems, timeouts and service/format errors are
//! reported as their own statuses and never silently fall back to another
//! backend.

mod embedding;
mod fusion;
mod identifier;
mod local;
mod local_model;
mod release;

pub use release::{resolve_reference, KbLoadStatus};

use crate::config::{FingerprintConfig, FingerprintMode};
use crate::llm::{ModelRouter, Role, RouterErrorKind};
use crate::types::{FingerprintInput, FingerprintResult, ModuleStatus, SharePolicy};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

struct FingerprintInner {
    config: FingerprintConfig,
    router: Option<Arc<ModelRouter>>,
    client: Option<reqwest::Client>,
    index_cache: Arc<Mutex<Option<Arc<local_model::CachedIndex>>>>,
    kb_cache: Arc<local::KbCache>,
    kb_status: Arc<RwLock<Option<KbLoadStatus>>>,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn build_inner(config: &FingerprintConfig, router: Option<Arc<ModelRouter>>) -> FingerprintInner {
    let client = if config.mode == FingerprintMode::Embedding {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()
    } else {
        None
    };
    FingerprintInner {
        config: config.clone(),
        router,
        client,
        index_cache: Arc::new(Mutex::new(None)),
        kb_cache: Arc::new(Mutex::new(None)),
        kb_status: Arc::new(RwLock::new(None)),
    }
}

/// Fill embedding endpoint fields from the router's `embedding` role when the
/// fingerprint config does not carry explicit values.
fn effective_embedding_config(
    config: &FingerprintConfig,
    router: &Option<Arc<ModelRouter>>,
) -> FingerprintConfig {
    let mut effective = config.clone();
    if matches!(
        effective.mode,
        FingerprintMode::Embedding | FingerprintMode::LocalModel
    ) {
        let needs_fields = non_empty(effective.base_url.as_deref()).is_none()
            || non_empty(effective.model.as_deref()).is_none()
            || (non_empty(effective.api_key.as_deref()).is_none()
                && non_empty(effective.api_key_env.as_deref()).is_none());
        if needs_fields {
            if let Some(router) = router {
                if let Ok(target) = router.resolve_role(Role::Embedding) {
                    if let Some(member) = target.members.first() {
                        if non_empty(effective.base_url.as_deref()).is_none() {
                            effective.base_url = Some(member.provider.base_url.clone());
                        }
                        if non_empty(effective.model.as_deref()).is_none() {
                            effective.model = Some(member.model.model.clone());
                        }
                        if non_empty(effective.api_key.as_deref()).is_none()
                            && non_empty(effective.api_key_env.as_deref()).is_none()
                        {
                            effective.api_key = member.provider.api_key.clone();
                            effective.api_key_env = member.provider.api_key_env.clone();
                        }
                    }
                }
            }
        }
    }
    effective
}

/// Whether the router's `embedding` role resolves to the same endpoint/model
/// as the effective fingerprint config. Used to attach configured pricing
/// without changing the selected backend's HTTP behavior.
fn router_matches_embedding(router: &ModelRouter, config: &FingerprintConfig) -> bool {
    let Ok(target) = router.resolve_role(Role::Embedding) else {
        return false;
    };
    let Some(member) = target.members.first() else {
        return false;
    };
    let same_model = member.model.model.trim() == config.model.as_deref().unwrap_or("").trim();
    let same_base = member.provider.base_url.trim().trim_end_matches('/')
        == config
            .base_url
            .as_deref()
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
    same_model && same_base
}

fn embedding_costs(router: &Option<Arc<ModelRouter>>, config: &FingerprintConfig) -> (f64, f64) {
    let Some(router) = router else {
        return (0.0, 0.0);
    };
    if !router_matches_embedding(router, config) {
        return (0.0, 0.0);
    }
    router
        .resolve_role(Role::Embedding)
        .ok()
        .and_then(|target| target.members.first().cloned())
        .map(|member| {
            (
                member.model.input_cost_per_1k,
                member.model.output_cost_per_1k,
            )
        })
        .unwrap_or((0.0, 0.0))
}

type FingerprintSnapshot = (
    FingerprintConfig,
    Option<Arc<ModelRouter>>,
    Option<reqwest::Client>,
    Arc<Mutex<Option<Arc<local_model::CachedIndex>>>>,
    Arc<local::KbCache>,
    Arc<RwLock<Option<KbLoadStatus>>>,
);

/// Fingerprint service with hot-reconfigurable configuration and an in-memory
/// index cache for `local_model` mode.
#[derive(Clone)]
pub struct FingerprintService {
    inner: Arc<RwLock<FingerprintInner>>,
}

impl fmt::Debug for FingerprintService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("FingerprintService")
            .field("config", &inner.config)
            .field("backend", &self.backend_name())
            .finish()
    }
}

fn load_kb_with_status(
    config: &FingerprintConfig,
    cache: &local::KbCache,
    status: &Arc<RwLock<Option<KbLoadStatus>>>,
) -> Result<Arc<Vec<local::KbEntry>>, String> {
    let result = local::load_kb_cached(config, cache);
    let entries = result.as_ref().map(|items| items.len()).unwrap_or(0);
    let error = result.as_ref().err().map(|e| e.as_str());
    let next = release::loaded_status(config, entries, error);
    *status.write().unwrap_or_else(|e| e.into_inner()) = Some(next);
    result
}

impl FingerprintService {
    /// Current knowledge-base load status. Before the first actual load this
    /// is `not_loaded` with configured and expected source information.
    pub fn kb_load_status(&self) -> KbLoadStatus {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(status) = guard
            .kb_status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return status.clone();
        }
        release::not_loaded(&guard.config)
    }

    /// Build a service from configuration. Redirects are disabled for the
    /// embedding HTTP client so shared content is never forwarded elsewhere.
    pub fn new(config: &FingerprintConfig) -> Self {
        Self {
            inner: Arc::new(RwLock::new(build_inner(config, None))),
        }
    }

    /// Build a service that can resolve the `embedding` role from `router`.
    pub fn with_router(config: &FingerprintConfig, router: Arc<ModelRouter>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(build_inner(config, Some(router)))),
        }
    }

    /// Hot-reconfigure the service; any cached index is cleared.
    pub fn reconfigure(&self, config: &FingerprintConfig, router: Option<Arc<ModelRouter>>) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        *guard = build_inner(config, router);
    }

    fn snapshot(&self) -> FingerprintSnapshot {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let effective = effective_embedding_config(&guard.config, &guard.router);
        (
            effective,
            guard.router.clone(),
            guard.client.clone(),
            guard.index_cache.clone(),
            guard.kb_cache.clone(),
            guard.kb_status.clone(),
        )
    }

    /// Identifier of the active backend, included in every result.
    pub fn backend_name(&self) -> String {
        let (config, _router, _client, _cache, _kb_cache, _kb_status) = self.snapshot();
        match config.mode {
            FingerprintMode::Local => "local-keyword".to_string(),
            FingerprintMode::Embedding => match non_empty(config.model.as_deref()) {
                Some(model) => format!("embedding:{model}"),
                None => "embedding:unconfigured".to_string(),
            },
            FingerprintMode::LocalModel => match non_empty(config.model.as_deref()) {
                Some(model) => format!("local-model:{model}"),
                None => "local-model:unconfigured".to_string(),
            },
            FingerprintMode::Unconfigured => "unconfigured".to_string(),
        }
    }

    /// Whether the selected backend has everything it needs to attempt a match.
    ///
    /// Local matching needs no external configuration; a missing custom KB is
    /// reported as an `Error` result from [`Self::match_material`]. Embedding
    /// and local-model modes require `base_url` and `model`; an API key is
    /// optional.
    pub fn is_configured(&self) -> bool {
        let (config, _router, _client, _cache, _kb_cache, _kb_status) = self.snapshot();
        match config.mode {
            FingerprintMode::Local => true,
            FingerprintMode::Embedding | FingerprintMode::LocalModel => {
                non_empty(config.base_url.as_deref()).is_some()
                    && non_empty(config.model.as_deref()).is_some()
            }
            FingerprintMode::Unconfigured => false,
        }
    }

    /// Lightweight configuration/connectivity probe used by
    /// `POST /api/config/test` (`target = "fingerprint"`). It never mutates state
    /// and never falls back to a different backend.
    pub async fn test_connection(&self) -> Result<String, (ModuleStatus, String)> {
        let (config, _router, _client, cache, kb_cache, kb_status) = self.snapshot();
        match config.mode {
            FingerprintMode::Unconfigured => Err((
                ModuleStatus::Unconfigured,
                "指纹服务未配置（mode=unconfigured）".to_string(),
            )),
            FingerprintMode::Local => {
                let entries =
                    load_kb_with_status(&config, &kb_cache, &kb_status).map_err(|error| {
                        (ModuleStatus::Error, format!("无法加载指纹知识库：{error}"))
                    })?;
                Ok(format!("本地指纹知识库可用（{} 条）", entries.len()))
            }
            FingerprintMode::Embedding | FingerprintMode::LocalModel => {
                if !self.is_configured() {
                    return Err((
                        ModuleStatus::Unconfigured,
                        "指纹服务未配置：需要同时配置 base_url 与 model".to_string(),
                    ));
                }
                let expected_dimension = if config.mode == FingerprintMode::LocalModel {
                    let index = local_model::cached_index(&config, &cache).map_err(|error| {
                        (
                            ModuleStatus::Error,
                            format!("无法加载本地模型指纹索引：{error}"),
                        )
                    })?;
                    let entries =
                        load_kb_with_status(&config, &kb_cache, &kb_status).map_err(|error| {
                            (ModuleStatus::Error, format!("无法加载指纹知识库：{error}"))
                        })?;
                    let ids: std::collections::HashSet<&str> =
                        entries.iter().map(|entry| entry.id.as_str()).collect();
                    for item in &index.entries {
                        if !ids.contains(item.kb_id.as_str()) {
                            return Err((
                                ModuleStatus::Error,
                                format!("索引引用了不存在的知识库条目：{}", item.kb_id),
                            ));
                        }
                    }
                    if let Some(model) = non_empty(config.model.as_deref()) {
                        local_model::validate_model_matches(&index.entries, model)
                            .map_err(|error| (ModuleStatus::Error, error))?;
                    }
                    Some(index.dimension)
                } else {
                    None
                };
                let router = crate::llm::router_from_fingerprint_config(&config);
                let inputs = vec!["baton fingerprint connectivity test".to_string()];
                let result =
                    router
                        .embeddings(Role::Embedding, &inputs)
                        .await
                        .map_err(|error| {
                            let status = match error.kind {
                                RouterErrorKind::Unconfigured => ModuleStatus::Unconfigured,
                                RouterErrorKind::Timeout { .. } => ModuleStatus::Timeout,
                                _ => ModuleStatus::Error,
                            };
                            let message = match error.kind {
                                RouterErrorKind::Timeout { timeout_secs } => {
                                    format!("指纹嵌入服务请求超时（超过 {timeout_secs} 秒）")
                                }
                                RouterErrorKind::Unconfigured => {
                                    format!("指纹嵌入服务未配置：{}", error.message)
                                }
                                _ => format!("指纹嵌入服务连接失败：{}", error.message),
                            };
                            (status, message)
                        })?;
                let dimension = result
                    .vectors
                    .first()
                    .map(|vector| vector.len())
                    .unwrap_or(0);
                if dimension == 0 {
                    return Err((ModuleStatus::Error, "指纹嵌入服务返回空向量".to_string()));
                }
                if let Some(expected) = expected_dimension {
                    if expected != 0 && dimension != expected {
                        return Err((
                            ModuleStatus::Error,
                            format!(
                                "嵌入向量维度与索引不一致（查询 {dimension} 维，索引 {expected} 维）"
                            ),
                        ));
                    }
                }
                let suffix = expected_dimension
                    .map(|expected| format!("，索引 {expected} 维"))
                    .unwrap_or_default();
                Ok(format!("指纹嵌入服务连接正常（维度 {dimension}{suffix}）"))
            }
        }
    }

    /// Whether the active backend sends requests outside the process. Used by
    /// the engine to enforce `max_cost_usd` before automatic report matching.
    pub fn uses_external_backend(&self) -> bool {
        matches!(
            self.snapshot().0.mode,
            FingerprintMode::Embedding | FingerprintMode::LocalModel
        )
    }

    /// Match one material version against the knowledge base.
    pub async fn match_material(
        &self,
        input: &FingerprintInput,
        policy: &SharePolicy,
    ) -> FingerprintResult {
        let started = Instant::now();
        let backend = self.backend_name();
        let (config, router, client, cache, kb_cache, kb_status) = self.snapshot();
        let loaded_kb: Option<Result<Arc<Vec<local::KbEntry>>, String>> = match config.mode {
            FingerprintMode::Local | FingerprintMode::Embedding | FingerprintMode::LocalModel => {
                Some(load_kb_with_status(&config, &kb_cache, &kb_status))
            }
            FingerprintMode::Unconfigured => None,
        };
        let kb_error = |error: &str| {
            FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!("无法加载指纹知识库：{error}"),
            )
        };
        let mut result = match config.mode {
            FingerprintMode::Local => match loaded_kb.as_ref() {
                Some(Ok(entries)) => local::match_local(&config, entries, input),
                Some(Err(error)) => kb_error(error),
                None => kb_error("知识库未加载"),
            },
            FingerprintMode::Embedding => {
                if !self.is_configured() {
                    FingerprintResult::failure(
                        ModuleStatus::Unconfigured,
                        &backend,
                        "指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model",
                    )
                } else {
                    match &client {
                        Some(client) => match loaded_kb.as_ref() {
                            Some(Ok(entries)) => match release::outbound_allowed(&config) {
                                Ok(true) => {
                                    let (input_cost, output_cost) =
                                        embedding_costs(&router, &config);
                                    embedding::match_embedding(
                                        &config,
                                        client,
                                        entries,
                                        input,
                                        policy,
                                        input_cost,
                                        output_cost,
                                    )
                                    .await
                                }
                                Ok(false) => FingerprintResult::failure(
                                    ModuleStatus::Unconfigured,
                                    &backend,
                                    "知识库外发未授权：请显式设置 fingerprint.kb_share_allowed=true，且发布包/策略允许外发",
                                ),
                                Err(error) => kb_error(&error),
                            },
                            Some(Err(error)) => kb_error(error),
                            None => kb_error("知识库未加载"),
                        },
                        None => FingerprintResult::failure(
                            ModuleStatus::Error,
                            &backend,
                            "无法初始化嵌入服务 HTTP 客户端",
                        ),
                    }
                }
            }
            FingerprintMode::LocalModel => {
                if !self.is_configured() {
                    FingerprintResult::failure(
                        ModuleStatus::Unconfigured,
                        &backend,
                        "本地模型指纹未配置：local_model 模式需要同时配置 base_url 与 model",
                    )
                } else {
                    match loaded_kb.as_ref() {
                        Some(Ok(entries)) => {
                            local_model::match_local_model(
                                &config,
                                router.as_deref(),
                                entries,
                                input,
                                policy,
                                &cache,
                            )
                            .await
                        }
                        Some(Err(error)) => kb_error(error),
                        None => kb_error("知识库未加载"),
                    }
                }
            }
            FingerprintMode::Unconfigured => FingerprintResult::failure(
                ModuleStatus::Unconfigured,
                &backend,
                "指纹服务未配置（mode=unconfigured）",
            ),
        };
        result.backend = backend;
        if let Some(Ok(entries)) = loaded_kb.as_ref() {
            apply_material_fusion(&config, entries, input, &mut result);
            let identifier_query = match config.mode {
                FingerprintMode::LocalModel => {
                    local_model::build_local_model_query_text(input, policy)
                }
                _ => embedding::build_query_text(input, policy),
            };
            identifier::apply_identifier_match(
                entries,
                &identifier_query,
                &mut result,
                config.max_candidates,
                Some(input.material_id.as_str()),
            );
        }
        result.duration_ms = started.elapsed().as_millis() as u64;
        result
    }

    /// Match free text (for example an executor report) against the knowledge
    /// base. Backend selection, thresholds, candidate limits, status semantics,
    /// privacy sanitization and error mapping mirror [`Self::match_material`];
    /// candidates carry no `material_version_id` because report text is not a
    /// material version. No backend silently falls back to another one.
    pub async fn match_text(&self, text: &str, policy: &SharePolicy) -> FingerprintResult {
        let started = Instant::now();
        let backend = self.backend_name();
        let (config, router, client, cache, kb_cache, kb_status) = self.snapshot();
        let loaded_kb: Option<Result<Arc<Vec<local::KbEntry>>, String>> = match config.mode {
            FingerprintMode::Local | FingerprintMode::Embedding | FingerprintMode::LocalModel => {
                Some(load_kb_with_status(&config, &kb_cache, &kb_status))
            }
            FingerprintMode::Unconfigured => None,
        };
        let kb_error = |error: &str| {
            FingerprintResult::failure(
                ModuleStatus::Error,
                &backend,
                format!("无法加载指纹知识库：{error}"),
            )
        };
        let mut result = match config.mode {
            FingerprintMode::Local => match loaded_kb.as_ref() {
                Some(Ok(entries)) => local::match_text_local(&config, entries, text),
                Some(Err(error)) => kb_error(error),
                None => kb_error("知识库未加载"),
            },
            FingerprintMode::Embedding => {
                if !self.is_configured() {
                    FingerprintResult::failure(
                        ModuleStatus::Unconfigured,
                        &backend,
                        "指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model",
                    )
                } else {
                    match &client {
                        Some(client) => match loaded_kb.as_ref() {
                            Some(Ok(entries)) => match release::outbound_allowed(&config) {
                                Ok(true) => {
                                    let (input_cost, output_cost) =
                                        embedding_costs(&router, &config);
                                    embedding::match_embedding_text(
                                        &config,
                                        client,
                                        entries,
                                        text,
                                        policy,
                                        input_cost,
                                        output_cost,
                                    )
                                    .await
                                }
                                Ok(false) => FingerprintResult::failure(
                                    ModuleStatus::Unconfigured,
                                    &backend,
                                    "知识库外发未授权：请显式设置 fingerprint.kb_share_allowed=true，且发布包/策略允许外发",
                                ),
                                Err(error) => kb_error(&error),
                            },
                            Some(Err(error)) => kb_error(error),
                            None => kb_error("知识库未加载"),
                        },
                        None => FingerprintResult::failure(
                            ModuleStatus::Error,
                            &backend,
                            "无法初始化嵌入服务 HTTP 客户端",
                        ),
                    }
                }
            }
            FingerprintMode::LocalModel => {
                if !self.is_configured() {
                    FingerprintResult::failure(
                        ModuleStatus::Unconfigured,
                        &backend,
                        "本地模型指纹未配置：local_model 模式需要同时配置 base_url 与 model",
                    )
                } else {
                    match loaded_kb.as_ref() {
                        Some(Ok(entries)) => {
                            local_model::match_local_model_text(
                                &config,
                                router.as_deref(),
                                entries,
                                text,
                                policy,
                                &cache,
                            )
                            .await
                        }
                        Some(Err(error)) => kb_error(error),
                        None => kb_error("知识库未加载"),
                    }
                }
            }
            FingerprintMode::Unconfigured => FingerprintResult::failure(
                ModuleStatus::Unconfigured,
                &backend,
                "指纹服务未配置（mode=unconfigured）",
            ),
        };
        result.backend = backend;
        if let Some(Ok(entries)) = loaded_kb.as_ref() {
            apply_text_fusion(&config, entries, text, &mut result);
            identifier::apply_identifier_match(
                entries,
                text,
                &mut result,
                config.max_candidates,
                None,
            );
        }
        result.duration_ms = started.elapsed().as_millis() as u64;
        result
    }
}

/// Merge the local keyword channel into a semantic material result when
/// fusion is enabled. Failures are preserved unchanged: fusion is a quality
/// improvement on successful semantic calls, not a fallback for broken ones.
fn apply_material_fusion(
    config: &FingerprintConfig,
    entries: &[local::KbEntry],
    input: &FingerprintInput,
    result: &mut FingerprintResult,
) {
    if !config.fusion
        || !matches!(
            config.mode,
            FingerprintMode::Embedding | FingerprintMode::LocalModel
        )
        || result.status.is_failure()
    {
        return;
    }
    let limit = fusion::pool_limit(config);
    let keyword = local::score_candidates(entries, input, fusion::FUSION_KEYWORD_MIN_SCORE, limit);
    let semantic = std::mem::take(&mut result.candidates);
    result.candidates = fusion::fuse_candidates(semantic, keyword, config.max_candidates);
    result.status = if result.candidates.is_empty() {
        ModuleStatus::NoMatch
    } else {
        ModuleStatus::Ok
    };
    result.backend = format!("hybrid:{}", result.backend);
}

/// Merge the local keyword channel into a semantic free-text result when
/// fusion is enabled.
fn apply_text_fusion(
    config: &FingerprintConfig,
    entries: &[local::KbEntry],
    text: &str,
    result: &mut FingerprintResult,
) {
    if !config.fusion
        || !matches!(
            config.mode,
            FingerprintMode::Embedding | FingerprintMode::LocalModel
        )
        || result.status.is_failure()
    {
        return;
    }
    let limit = fusion::pool_limit(config);
    let keyword =
        local::score_text_candidates(entries, text, fusion::FUSION_KEYWORD_MIN_SCORE, limit);
    let semantic = std::mem::take(&mut result.candidates);
    result.candidates = fusion::fuse_candidates(semantic, keyword, config.max_candidates);
    result.status = if result.candidates.is_empty() {
        ModuleStatus::NoMatch
    } else {
        ModuleStatus::Ok
    };
    result.backend = format!("hybrid:{}", result.backend);
}

#[cfg(test)]
mod tests;
