//! Runtime configuration.
//!
//! Configuration can come from four layers, in decreasing priority:
//!
//! 1. CLI overrides applied by `main.rs`;
//! 2. legacy `BATON_*` environment variables;
//! 3. a TOML configuration file (default `~/.config/baton/config.toml`,
//!    overridable with `--config` or `BATON_CONFIG`);
//! 4. built-in defaults.
//!
//! `AppConfig::from_env()` remains the legacy environment-only entry point.
//! `AppConfig::load(path)` reads TOML (when present) and applies environment
//! overrides on top. Legacy environment variables are materialized into the
//! unified provider/model/pool/role catalog so the router and the config API
//! share one representation.
//!
//! All structs holding API keys implement `Debug` with `[REDACTED]` output.

pub use crate::llm::{
    ModelConfig, ModelRouter, PoolConfig, ProviderConfig, ProviderKind, Role, RoleConfig,
};
use crate::types::{
    PlannerMode, DEFAULT_MAX_FILES_PER_UPLOAD, DEFAULT_MAX_ROUNDS_PER_PROBLEM,
    DEFAULT_MAX_TASKS_PER_ROUND, DEFAULT_MAX_UPLOAD_BYTES, DEFAULT_MAX_WORKERS,
    DEFAULT_OUTPUT_LIMIT_BYTES, DEFAULT_SHELL_TIMEOUT_SECS, PROBE_IN_MEMORY_LIMIT_BYTES,
};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub use crate::llm::{resolve_api_key, Role as ModelRole};

pub const DEFAULT_CONFIG_RELATIVE: &str = ".config/baton/config.toml";

/// Default short wait (milliseconds) used to batch sibling report arrivals
/// before starting the next decision round. `0` disables batching.
pub const DEFAULT_REPORT_BATCH_WAIT_MS: u64 = 3000;

/// Default staggered hedged-fallback delay (milliseconds) for multi-member
/// chat pools. When the current pool member has not answered within this
/// window the next member is started concurrently; the first valid response
/// wins. `0` disables hedging and keeps strict sequential failover.
pub const DEFAULT_MODEL_HEDGE_DELAY_MS: u64 = 8_000;

#[derive(Clone)]
pub struct WorkflowConfig {
    pub mode: PlannerMode,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub timeout_secs: u64,
    pub input_cost_per_1k: f64,
    pub output_cost_per_1k: f64,
    /// Cost attributed to each mock planner call (used by budget tests/demos).
    pub mock_cost_per_call_usd: f64,
}

impl fmt::Debug for WorkflowConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkflowConfig")
            .field("mode", &self.mode)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("timeout_secs", &self.timeout_secs)
            .field("input_cost_per_1k", &self.input_cost_per_1k)
            .field("output_cost_per_1k", &self.output_cost_per_1k)
            .field("mock_cost_per_call_usd", &self.mock_cost_per_call_usd)
            .finish()
    }
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            mode: PlannerMode::Unconfigured,
            base_url: None,
            api_key: None,
            model: None,
            timeout_secs: 60,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            mock_cost_per_call_usd: 0.0,
        }
    }
}

impl WorkflowConfig {
    pub fn is_configured(&self) -> bool {
        match self.mode {
            PlannerMode::Mock => true,
            PlannerMode::Real => {
                non_empty(self.base_url.as_deref()).is_some()
                    && non_empty(self.model.as_deref()).is_some()
            }
            PlannerMode::Unconfigured => false,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        self.mode.as_str()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FingerprintMode {
    Local,
    Embedding,
    LocalModel,
    Unconfigured,
}

impl FingerprintMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Embedding => "embedding",
            Self::LocalModel => "local_model",
            Self::Unconfigured => "unconfigured",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "embedding" | "service" => Some(Self::Embedding),
            "local_model" | "local-model" | "localmodel" => Some(Self::LocalModel),
            "unconfigured" | "none" => Some(Self::Unconfigured),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct FingerprintConfig {
    pub mode: FingerprintMode,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub model: Option<String>,
    pub timeout_secs: u64,
    pub kb_path: PathBuf,
    /// Precomputed embedding index used by `local_model` mode.
    pub index_path: Option<PathBuf>,
    pub min_score: f64,
    pub max_candidates: usize,
    /// Fuse keyword and semantic candidates (hybrid retrieval) for
    /// `embedding` and `local_model` modes. Off by default so the existing
    /// single-backend semantics are preserved.
    pub fusion: bool,
    /// Explicit approval to send KB text to an external embedding endpoint.
    /// Local loading never implies external sharing; release manifests may
    /// additionally restrict this.
    pub kb_share_allowed: bool,
}

impl fmt::Debug for FingerprintConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintConfig")
            .field("mode", &self.mode)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_env", &self.api_key_env)
            .field("model", &self.model)
            .field("timeout_secs", &self.timeout_secs)
            .field("kb_path", &self.kb_path)
            .field("index_path", &self.index_path)
            .field("min_score", &self.min_score)
            .field("max_candidates", &self.max_candidates)
            .field("fusion", &self.fusion)
            .field("kb_share_allowed", &self.kb_share_allowed)
            .finish()
    }
}

impl Default for FingerprintConfig {
    fn default() -> Self {
        Self {
            mode: FingerprintMode::Local,
            base_url: None,
            api_key: None,
            api_key_env: None,
            model: None,
            timeout_secs: 30,
            kb_path: PathBuf::from("data/knowledge.jsonl"),
            index_path: None,
            min_score: 0.28,
            max_candidates: 3,
            fusion: false,
            kb_share_allowed: false,
        }
    }
}

impl FingerprintConfig {
    pub fn is_configured(&self) -> bool {
        match self.mode {
            FingerprintMode::Local => true,
            FingerprintMode::Embedding | FingerprintMode::LocalModel => {
                non_empty(self.base_url.as_deref()).is_some()
                    && non_empty(self.model.as_deref()).is_some()
            }
            FingerprintMode::Unconfigured => false,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        self.mode.as_str()
    }

    pub fn resolved_api_key(&self) -> Option<String> {
        resolve_api_key(self.api_key.as_deref(), self.api_key_env.as_deref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchProvider {
    Searxng,
    Tavily,
    Brave,
    DuckDuckGo,
    DeepSeek,
}

impl SearchProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Searxng => "searxng",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::DuckDuckGo => "duckduckgo",
            Self::DeepSeek => "deepseek",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "searxng" | "searx" => Some(Self::Searxng),
            "tavily" => Some(Self::Tavily),
            "brave" => Some(Self::Brave),
            "duckduckgo" | "ddg" => Some(Self::DuckDuckGo),
            "deepseek" | "deep-seek" | "deep_seek" => Some(Self::DeepSeek),
            _ => None,
        }
    }
}

pub const DEFAULT_DEEPSEEK_SEARCH_BASE_URL: &str = "https://api.deepseek.com/v1";

#[derive(Clone)]
pub struct SearchConfig {
    pub provider: Option<SearchProvider>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub timeout_secs: u64,
    pub max_results: usize,
    /// Requested result count sent to providers that support it (DeepSeek 1..=50).
    pub count: usize,
    /// Whether DeepSeek should return full page content.
    pub need_content: bool,
    pub ori_question: Option<String>,
    pub localization: Option<String>,
}

impl fmt::Debug for SearchConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchConfig")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_env", &self.api_key_env)
            .field("timeout_secs", &self.timeout_secs)
            .field("max_results", &self.max_results)
            .field("count", &self.count)
            .field("need_content", &self.need_content)
            .field("ori_question", &self.ori_question)
            .field("localization", &self.localization)
            .finish()
    }
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            provider: None,
            base_url: None,
            api_key: None,
            api_key_env: None,
            timeout_secs: 15,
            max_results: 6,
            count: 6,
            need_content: false,
            ori_question: None,
            localization: None,
        }
    }
}

impl SearchConfig {
    pub fn resolved_api_key(&self) -> Option<String> {
        resolve_api_key(self.api_key.as_deref(), self.api_key_env.as_deref())
    }

    pub fn is_configured(&self) -> bool {
        let Some(provider) = self.provider else {
            return false;
        };
        match provider {
            SearchProvider::Searxng => non_empty(self.base_url.as_deref()).is_some(),
            SearchProvider::Tavily | SearchProvider::Brave | SearchProvider::DeepSeek => {
                self.resolved_api_key().is_some()
            }
            SearchProvider::DuckDuckGo => true,
        }
    }

    pub fn mode_label(&self) -> String {
        match self.provider {
            Some(p) => p.as_str().to_string(),
            None => "unconfigured".to_string(),
        }
    }

    pub fn effective_base_url(&self) -> Option<String> {
        self.base_url.clone().or_else(|| match self.provider {
            Some(SearchProvider::Tavily) => Some("https://api.tavily.com".to_string()),
            Some(SearchProvider::Brave) => Some("https://api.search.brave.com".to_string()),
            Some(SearchProvider::DuckDuckGo) => Some("https://html.duckduckgo.com".to_string()),
            Some(SearchProvider::DeepSeek) => Some(DEFAULT_DEEPSEEK_SEARCH_BASE_URL.to_string()),
            _ => None,
        })
    }
}

#[derive(Clone)]
pub struct DialogueConfig {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub small_model: Option<String>,
    pub reasoning_model: Option<String>,
    pub timeout_secs: u64,
}

impl fmt::Debug for DialogueConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialogueConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("small_model", &self.small_model)
            .field("reasoning_model", &self.reasoning_model)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

impl Default for DialogueConfig {
    fn default() -> Self {
        Self {
            base_url: None,
            api_key: None,
            small_model: None,
            reasoning_model: None,
            timeout_secs: 60,
        }
    }
}

/// Model-assisted Probe configuration.
///
/// Disabled by default so existing mock/offline behavior and tests stay
/// unchanged. When enabled, the Probe module asks the `exploration` role for a
/// read-only analysis (summary, observations, fingerprint text and knowledge
/// queries); remote probes can request the same analysis for captured network
/// responses.
#[derive(Clone, Debug)]
pub struct ProbeConfig {
    pub enabled: bool,
    pub max_input_chars: usize,
    pub timeout_secs: u64,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_input_chars: 6000,
            timeout_secs: 60,
        }
    }
}

pub const PROBE_MAX_INPUT_CHARS_MIN: usize = 500;
pub const PROBE_MAX_INPUT_CHARS_MAX: usize = 20_000;

pub fn validate_probe_config(probe: &ProbeConfig) -> Result<(), String> {
    if !(PROBE_MAX_INPUT_CHARS_MIN..=PROBE_MAX_INPUT_CHARS_MAX).contains(&probe.max_input_chars) {
        return Err(format!(
            "probe.max_input_chars 必须在 {PROBE_MAX_INPUT_CHARS_MIN} 到 {PROBE_MAX_INPUT_CHARS_MAX} 之间"
        ));
    }
    if probe.timeout_secs == 0 {
        return Err("probe.timeout_secs 必须大于 0".to_string());
    }
    Ok(())
}

/// Automatic lifecycle for the local embedding service used by
/// `fingerprint.mode = "local_model"`.
///
/// When `auto_start` is true and the configured fingerprint endpoint is a
/// loopback URL that is not already reachable, Baton starts
/// `scripts/fingerprint/serve_embeddings.py` as a child process on startup and
/// waits for `/health` before serving requests. The child is terminated when
/// Baton shuts down. Remote endpoints are never auto-started.
#[derive(Clone, Debug)]
pub struct EmbeddingServiceConfig {
    pub auto_start: bool,
    pub python: Option<PathBuf>,
    pub script: PathBuf,
    pub model: Option<PathBuf>,
    pub startup_timeout_secs: u64,
    pub log_path: Option<PathBuf>,
}

impl Default for EmbeddingServiceConfig {
    fn default() -> Self {
        Self {
            auto_start: true,
            python: None,
            script: PathBuf::from("scripts/fingerprint/serve_embeddings.py"),
            model: None,
            startup_timeout_secs: 60,
            log_path: None,
        }
    }
}

impl DialogueConfig {
    pub fn is_configured(&self) -> bool {
        non_empty(self.base_url.as_deref()).is_some()
            && non_empty(self.small_model.as_deref()).is_some()
            && non_empty(self.reasoning_model.as_deref()).is_some()
    }

    pub fn mode_label(&self) -> &'static str {
        if self.is_configured() {
            "configured"
        } else {
            "unconfigured"
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LimitsConfig {
    pub max_cost_usd: Option<f64>,
    pub max_wall_seconds: Option<u64>,
}

pub const CUSTOM_TOOL_TIMEOUT_DEFAULT_SECS: u64 = 60;
pub const CUSTOM_TOOL_TIMEOUT_MIN_SECS: u64 = 1;
pub const CUSTOM_TOOL_TIMEOUT_MAX_SECS: u64 = 600;

/// Test-only fault injection hooks. Never populated from environment variables.
#[derive(Debug, Default)]
pub struct Faults {
    snapshot_write_failures: AtomicUsize,
    /// When set, a committed decision round pauses (after commit, before
    /// returning) and notifies this handle so a test can simulate a crash
    /// after commit but before the client receives a response.
    pub pause_after_round_commit: Option<Arc<tokio::sync::Notify>>,
    /// Awaited while paused after commit. Tests may abort the app instead.
    pub release_after_round_commit: Arc<tokio::sync::Notify>,
}

impl Faults {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_next_snapshot_writes(&self, count: usize) {
        self.snapshot_write_failures.store(count, Ordering::SeqCst);
    }

    pub fn take_snapshot_write_failure(&self) -> bool {
        let current = self.snapshot_write_failures.load(Ordering::SeqCst);
        if current == 0 {
            return false;
        }
        self.snapshot_write_failures.fetch_sub(1, Ordering::SeqCst);
        true
    }
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub bind: String,
    pub data_dir: PathBuf,
    pub workflow: WorkflowConfig,
    pub fingerprint: FingerprintConfig,
    pub search: SearchConfig,
    pub dialogue: DialogueConfig,
    pub probe: ProbeConfig,
    pub embedding_service: EmbeddingServiceConfig,
    pub limits: LimitsConfig,
    pub max_workers: usize,
    /// `0` means unlimited upload size.
    pub max_upload_bytes: usize,
    pub max_files_per_upload: usize,
    /// Internal threshold for full in-memory probing; larger attachments use
    /// the bounded streaming path. Not exposed as a user configuration field.
    pub probe_in_memory_limit_bytes: u64,
    pub max_tasks_per_round: usize,
    pub max_rounds_per_problem: u64,
    /// Short wait for sibling reports before starting the next decision round
    /// when only pending reports triggered it and other attempts are still
    /// running. `0` disables report batching.
    pub report_batch_wait_ms: u64,
    /// Staggered hedged-fallback delay (ms) for multi-member chat pools;
    /// `0` disables hedging.
    pub model_hedge_delay_ms: u64,
    pub event_retention: Option<usize>,
    pub shell_timeout_secs: u64,
    pub output_limit_bytes: usize,
    pub global_private_markers: Vec<String>,
    /// Unified model catalog (TOML or materialized legacy env config).
    pub providers: BTreeMap<String, ProviderConfig>,
    pub models: BTreeMap<String, ModelConfig>,
    pub pools: BTreeMap<String, PoolConfig>,
    pub roles: RoleConfig,
    /// Absolute path of the configuration file (when loaded/resolved).
    pub config_path: Option<PathBuf>,
    pub config_exists: bool,
    /// True when mock mode was explicitly requested (env `mock` or `--mock`).
    pub mock_override: bool,
    /// True when legacy dialogue env semantics require the historical endpoint
    /// normalization (`/chat/completions` without adding `/v1`).
    pub legacy_endpoint_style: bool,
    pub faults: Arc<Faults>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8787".to_string(),
            data_dir: PathBuf::from("baton-data"),
            workflow: WorkflowConfig::default(),
            fingerprint: FingerprintConfig::default(),
            search: SearchConfig::default(),
            dialogue: DialogueConfig::default(),
            probe: ProbeConfig::default(),
            embedding_service: EmbeddingServiceConfig::default(),
            limits: LimitsConfig::default(),
            max_workers: DEFAULT_MAX_WORKERS,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            max_files_per_upload: DEFAULT_MAX_FILES_PER_UPLOAD,
            probe_in_memory_limit_bytes: PROBE_IN_MEMORY_LIMIT_BYTES,
            max_tasks_per_round: DEFAULT_MAX_TASKS_PER_ROUND,
            max_rounds_per_problem: DEFAULT_MAX_ROUNDS_PER_PROBLEM,
            report_batch_wait_ms: DEFAULT_REPORT_BATCH_WAIT_MS,
            model_hedge_delay_ms: DEFAULT_MODEL_HEDGE_DELAY_MS,
            event_retention: None,
            shell_timeout_secs: DEFAULT_SHELL_TIMEOUT_SECS,
            output_limit_bytes: DEFAULT_OUTPUT_LIMIT_BYTES,
            global_private_markers: Vec::new(),
            providers: BTreeMap::new(),
            models: BTreeMap::new(),
            pools: BTreeMap::new(),
            roles: RoleConfig::default(),
            config_path: None,
            config_exists: false,
            mock_override: false,
            legacy_endpoint_style: false,
            faults: Arc::new(Faults::default()),
        }
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn env_str(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(|v| {
        let trimmed = v.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    })
}

fn env_u64(name: &str) -> Option<u64> {
    env_str(name).and_then(|v| v.parse::<u64>().ok())
}

fn env_f64(name: &str) -> Option<f64> {
    env_str(name).and_then(|v| v.parse::<f64>().ok())
}

fn env_usize(name: &str) -> Option<usize> {
    env_str(name).and_then(|v| v.parse::<usize>().ok())
}

fn parse_markers(raw: Option<String>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for part in raw.split([',', '，', ';', '；', '\n', '\r']) {
        let marker = part.trim();
        if marker.len() < 2 {
            continue;
        }
        if out.iter().any(|existing| existing == marker) {
            continue;
        }
        out.push(marker.to_string());
    }
    out
}

/// Default configuration path (`$XDG_CONFIG_HOME/baton/config.toml` or
/// `~/.config/baton/config.toml`), made absolute when possible.
pub fn default_config_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let path = base.join("baton").join("config.toml");
    absolutize(path)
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

/// Resolve the effective config path: explicit argument > `BATON_CONFIG` >
/// default path.
pub fn resolve_config_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(path) = explicit {
        return absolutize(path);
    }
    if let Some(env_path) = env_str("BATON_CONFIG") {
        return absolutize(PathBuf::from(env_path));
    }
    default_config_path()
}

/// Parse a legacy `BATON_FINGERPRINT_MODE` value (unknown -> local, matching
/// historical behaviour).
fn parse_legacy_fingerprint_mode(raw: Option<&str>) -> FingerprintMode {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => FingerprintMode::parse(value).unwrap_or(FingerprintMode::Local),
        None => FingerprintMode::Local,
    }
}

// ---------------------------------------------------------------------------
// Environment snapshot
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct EnvValues {
    bind: Option<String>,
    data_dir: Option<String>,
    max_workers: Option<usize>,
    max_upload_bytes: Option<usize>,
    max_files: Option<usize>,
    max_tasks_per_round: Option<usize>,
    max_rounds_per_problem: Option<u64>,
    report_batch_wait_ms: Option<u64>,
    model_hedge_delay_ms: Option<u64>,
    event_retention: Option<usize>,
    shell_timeout_secs: Option<u64>,
    output_limit_bytes: Option<usize>,
    private_markers: Option<String>,
    max_cost_usd: Option<f64>,
    max_wall_seconds: Option<u64>,

    workflow_mode: Option<String>,
    workflow_base_url: Option<String>,
    workflow_api_key: Option<String>,
    workflow_model: Option<String>,
    workflow_timeout_secs: Option<u64>,
    workflow_input_cost: Option<f64>,
    workflow_output_cost: Option<f64>,
    mock_call_cost: Option<f64>,

    fingerprint_mode: Option<String>,
    fingerprint_base_url: Option<String>,
    fingerprint_api_key: Option<String>,
    fingerprint_api_key_env: Option<String>,
    fingerprint_model: Option<String>,
    fingerprint_timeout_secs: Option<u64>,
    fingerprint_kb: Option<String>,
    fingerprint_index: Option<String>,
    fingerprint_min_score: Option<f64>,
    fingerprint_max_candidates: Option<usize>,
    fingerprint_fusion: Option<bool>,
    fingerprint_kb_share_allowed: Option<bool>,

    search_provider: Option<String>,
    search_base_url: Option<String>,
    search_api_key: Option<String>,
    search_api_key_env: Option<String>,
    search_timeout_secs: Option<u64>,
    search_max_results: Option<usize>,
    search_count: Option<usize>,
    search_need_content: Option<bool>,
    search_ori_question: Option<String>,
    search_localization: Option<String>,

    dialogue_base_url: Option<String>,
    dialogue_api_key: Option<String>,
    dialogue_small_model: Option<String>,
    dialogue_reasoning_model: Option<String>,
    dialogue_timeout_secs: Option<u64>,

    probe_enabled: Option<bool>,
    probe_max_input_chars: Option<usize>,
    probe_timeout_secs: Option<u64>,

    embedding_auto_start: Option<bool>,
    embedding_python: Option<String>,
    embedding_script: Option<String>,
    embedding_model: Option<String>,
    embedding_startup_timeout_secs: Option<u64>,
    embedding_log: Option<String>,
}

impl EnvValues {
    fn collect() -> Self {
        let need_content =
            env_str("BATON_SEARCH_NEED_CONTENT").map(|v| crate::util::parse_boolish(&v));
        Self {
            bind: env_str("BATON_BIND"),
            data_dir: env_str("BATON_DATA_DIR"),
            max_workers: env_usize("BATON_MAX_WORKERS"),
            max_upload_bytes: env_usize("BATON_MAX_UPLOAD_BYTES"),
            max_files: env_usize("BATON_MAX_FILES"),
            max_tasks_per_round: env_usize("BATON_MAX_TASKS_PER_ROUND"),
            max_rounds_per_problem: env_u64("BATON_MAX_ROUNDS_PER_PROBLEM"),
            report_batch_wait_ms: env_u64("BATON_REPORT_BATCH_WAIT_MS"),
            model_hedge_delay_ms: env_u64("BATON_MODEL_HEDGE_DELAY_MS"),
            event_retention: env_usize("BATON_EVENT_RETENTION"),
            shell_timeout_secs: env_u64("BATON_SHELL_TIMEOUT_SECS"),
            output_limit_bytes: env_usize("BATON_OUTPUT_LIMIT_BYTES"),
            private_markers: env_str("BATON_PRIVATE_MARKERS"),
            max_cost_usd: env_f64("BATON_MAX_COST_USD"),
            max_wall_seconds: env_u64("BATON_MAX_WALL_SECONDS"),

            workflow_mode: env_str("BATON_WORKFLOW_MODE"),
            workflow_base_url: env_str("BATON_WORKFLOW_BASE_URL"),
            workflow_api_key: env_str("BATON_WORKFLOW_API_KEY"),
            workflow_model: env_str("BATON_WORKFLOW_MODEL"),
            workflow_timeout_secs: env_u64("BATON_WORKFLOW_TIMEOUT_SECS"),
            workflow_input_cost: env_f64("BATON_WORKFLOW_INPUT_COST_PER_1K"),
            workflow_output_cost: env_f64("BATON_WORKFLOW_OUTPUT_COST_PER_1K"),
            mock_call_cost: env_f64("BATON_MOCK_CALL_COST_USD"),

            fingerprint_mode: env_str("BATON_FINGERPRINT_MODE"),
            fingerprint_base_url: env_str("BATON_FINGERPRINT_BASE_URL"),
            fingerprint_api_key: env_str("BATON_FINGERPRINT_API_KEY"),
            fingerprint_api_key_env: env_str("BATON_FINGERPRINT_API_KEY_ENV"),
            fingerprint_model: env_str("BATON_FINGERPRINT_MODEL"),
            fingerprint_timeout_secs: env_u64("BATON_FINGERPRINT_TIMEOUT_SECS"),
            fingerprint_kb: env_str("BATON_FINGERPRINT_KB"),
            fingerprint_index: env_str("BATON_FINGERPRINT_INDEX"),
            fingerprint_min_score: env_f64("BATON_FINGERPRINT_MIN_SCORE"),
            fingerprint_max_candidates: env_usize("BATON_FINGERPRINT_MAX_CANDIDATES"),
            fingerprint_fusion: env_str("BATON_FINGERPRINT_FUSION")
                .map(|value| crate::util::parse_boolish(&value)),
            fingerprint_kb_share_allowed: env_str("BATON_FINGERPRINT_KB_SHARE_ALLOWED")
                .map(|value| crate::util::parse_boolish(&value)),

            search_provider: env_str("BATON_SEARCH_PROVIDER"),
            search_base_url: env_str("BATON_SEARCH_BASE_URL"),
            search_api_key: env_str("BATON_SEARCH_API_KEY"),
            search_api_key_env: env_str("BATON_SEARCH_API_KEY_ENV"),
            search_timeout_secs: env_u64("BATON_SEARCH_TIMEOUT_SECS"),
            search_max_results: env_usize("BATON_SEARCH_MAX_RESULTS"),
            search_count: env_usize("BATON_SEARCH_COUNT"),
            search_need_content: need_content,
            search_ori_question: env_str("BATON_SEARCH_ORI_QUESTION"),
            search_localization: env_str("BATON_SEARCH_LOCALIZATION"),

            dialogue_base_url: env_str("BATON_DIALOGUE_BASE_URL"),
            dialogue_api_key: env_str("BATON_DIALOGUE_API_KEY"),
            dialogue_small_model: env_str("BATON_DIALOGUE_SMALL_MODEL"),
            dialogue_reasoning_model: env_str("BATON_DIALOGUE_REASONING_MODEL"),
            dialogue_timeout_secs: env_u64("BATON_DIALOGUE_TIMEOUT_SECS"),

            probe_enabled: env_str("BATON_PROBE_ENABLED")
                .map(|value| crate::util::parse_boolish(&value)),
            probe_max_input_chars: env_usize("BATON_PROBE_MAX_INPUT_CHARS"),
            probe_timeout_secs: env_u64("BATON_PROBE_TIMEOUT_SECS"),

            embedding_auto_start: env_str("BATON_EMBEDDING_AUTO_START")
                .map(|value| crate::util::parse_boolish(&value)),
            embedding_python: env_str("BATON_EMBEDDING_PYTHON"),
            embedding_script: env_str("BATON_EMBEDDING_SCRIPT"),
            embedding_model: env_str("BATON_EMBEDDING_MODEL"),
            embedding_startup_timeout_secs: env_u64("BATON_EMBEDDING_STARTUP_TIMEOUT_SECS"),
            embedding_log: env_str("BATON_EMBEDDING_LOG"),
        }
    }

    fn has_workflow_endpoint(&self) -> bool {
        self.workflow_base_url.is_some()
            || self.workflow_api_key.is_some()
            || self.workflow_model.is_some()
    }

    fn has_dialogue_endpoint(&self) -> bool {
        self.dialogue_base_url.is_some()
            || self.dialogue_api_key.is_some()
            || self.dialogue_small_model.is_some()
            || self.dialogue_reasoning_model.is_some()
    }

    fn has_dialogue_any(&self) -> bool {
        self.has_dialogue_endpoint() || self.dialogue_timeout_secs.is_some()
    }

    fn has_fingerprint_any(&self) -> bool {
        self.fingerprint_mode.is_some()
            || self.fingerprint_base_url.is_some()
            || self.fingerprint_api_key.is_some()
            || self.fingerprint_api_key_env.is_some()
            || self.fingerprint_model.is_some()
            || self.fingerprint_timeout_secs.is_some()
            || self.fingerprint_kb.is_some()
            || self.fingerprint_index.is_some()
            || self.fingerprint_min_score.is_some()
            || self.fingerprint_max_candidates.is_some()
            || self.fingerprint_fusion.is_some()
            || self.fingerprint_kb_share_allowed.is_some()
    }

    fn has_fingerprint_endpoint(&self) -> bool {
        self.fingerprint_base_url.is_some()
            || self.fingerprint_api_key.is_some()
            || self.fingerprint_api_key_env.is_some()
            || self.fingerprint_model.is_some()
    }
}

fn apply_common_env(cfg: &mut AppConfig, env: &EnvValues) {
    if let Some(bind) = &env.bind {
        cfg.bind = bind.clone();
    }
    if let Some(dir) = &env.data_dir {
        cfg.data_dir = PathBuf::from(dir);
    }
    if let Some(v) = env.max_workers {
        cfg.max_workers = v.max(1);
    }
    if let Some(v) = env.max_upload_bytes {
        // 0 means unlimited; non-zero values keep the explicit limit.
        cfg.max_upload_bytes = v;
    }
    if let Some(v) = env.max_files {
        cfg.max_files_per_upload = v.max(1);
    }
    if let Some(v) = env.max_tasks_per_round {
        cfg.max_tasks_per_round = v.max(1);
    }
    if let Some(v) = env.max_rounds_per_problem {
        cfg.max_rounds_per_problem = v.max(1);
    }
    if let Some(v) = env.report_batch_wait_ms {
        cfg.report_batch_wait_ms = v;
    }
    if let Some(v) = env.model_hedge_delay_ms {
        cfg.model_hedge_delay_ms = v.min(60_000);
    }
    if let Some(v) = env.event_retention {
        cfg.event_retention = if v == 0 { None } else { Some(v) };
    }
    if let Some(v) = env.shell_timeout_secs {
        cfg.shell_timeout_secs = v.max(1);
    }
    if let Some(v) = env.output_limit_bytes {
        cfg.output_limit_bytes = v.max(1024);
    }
    if env.private_markers.is_some() {
        cfg.global_private_markers = parse_markers(env.private_markers.clone());
    }
    if let Some(v) = env.max_cost_usd {
        cfg.limits.max_cost_usd = Some(v);
    }
    if let Some(v) = env.max_wall_seconds {
        cfg.limits.max_wall_seconds = Some(v);
    }
    if let Some(v) = env.probe_enabled {
        cfg.probe.enabled = v;
    }
    if let Some(v) = env.probe_max_input_chars {
        cfg.probe.max_input_chars = v.clamp(PROBE_MAX_INPUT_CHARS_MIN, PROBE_MAX_INPUT_CHARS_MAX);
    }
    if let Some(v) = env.probe_timeout_secs {
        cfg.probe.timeout_secs = v.max(1);
    }
    if let Some(v) = env.embedding_auto_start {
        cfg.embedding_service.auto_start = v;
    }
    if let Some(v) = &env.embedding_python {
        cfg.embedding_service.python = Some(PathBuf::from(v));
    }
    if let Some(v) = &env.embedding_script {
        cfg.embedding_service.script = PathBuf::from(v);
    }
    if let Some(v) = &env.embedding_model {
        cfg.embedding_service.model = Some(PathBuf::from(v));
    }
    if let Some(v) = env.embedding_startup_timeout_secs {
        cfg.embedding_service.startup_timeout_secs = v.max(1);
    }
    if let Some(v) = &env.embedding_log {
        cfg.embedding_service.log_path = Some(PathBuf::from(v));
    }
}

// ---------------------------------------------------------------------------
// TOML schema
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlConfig {
    server: TomlServer,
    limits: TomlLimits,
    providers: BTreeMap<String, TomlProvider>,
    models: BTreeMap<String, TomlModel>,
    pools: BTreeMap<String, TomlPool>,
    roles: TomlRoles,
    search: TomlSearch,
    fingerprint: TomlFingerprint,
    dialogue: TomlDialogue,
    probe: TomlProbe,
    embedding_service: TomlEmbeddingService,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlServer {
    bind: Option<String>,
    data_dir: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlLimits {
    max_workers: Option<usize>,
    max_upload_bytes: Option<usize>,
    max_files: Option<usize>,
    max_tasks_per_round: Option<usize>,
    max_rounds_per_problem: Option<u64>,
    report_batch_wait_ms: Option<u64>,
    model_hedge_delay_ms: Option<u64>,
    shell_timeout_secs: Option<u64>,
    output_limit_bytes: Option<usize>,
    max_cost_usd: Option<f64>,
    max_wall_seconds: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
struct TomlProvider {
    #[serde(default = "default_provider_kind")]
    kind: String,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn default_provider_kind() -> String {
    "openai_compatible".to_string()
}

#[derive(Debug, serde::Deserialize)]
struct TomlModel {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default)]
    max_tokens: Option<u64>,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(default)]
    reasoning_effort: Option<String>,
    #[serde(default)]
    input_cost_per_1k: Option<f64>,
    #[serde(default)]
    output_cost_per_1k: Option<f64>,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
struct TomlPool {
    #[serde(default)]
    members: Option<Vec<String>>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlRoles {
    workflow_main: Option<String>,
    exploration: Option<String>,
    dialogue_organizer: Option<String>,
    dialogue_reasoning: Option<String>,
    embedding: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlSearch {
    provider: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    api_key_env: Option<String>,
    timeout_secs: Option<u64>,
    max_results: Option<usize>,
    count: Option<usize>,
    need_content: Option<bool>,
    ori_question: Option<String>,
    localization: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlFingerprint {
    mode: Option<String>,
    kb_path: Option<String>,
    index_path: Option<String>,
    min_score: Option<f64>,
    max_candidates: Option<usize>,
    timeout_secs: Option<u64>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    api_key_env: Option<String>,
    fusion: Option<bool>,
    kb_share_allowed: Option<bool>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlDialogue {
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlProbe {
    enabled: Option<bool>,
    max_input_chars: Option<usize>,
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct TomlEmbeddingService {
    auto_start: Option<bool>,
    python: Option<String>,
    script: Option<String>,
    model: Option<String>,
    startup_timeout_secs: Option<u64>,
    log_path: Option<String>,
}

fn trim_opt(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Normalize a configured reasoning effort.
///
/// `off` maps to `none`; empty/`auto`/`default` map to `None` (do not send a
/// `reasoning_effort` field); valid values are trimmed and lowercased.
pub fn normalize_reasoning_effort(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "auto" | "default" => Ok(None),
        "off" => Ok(Some("none".to_string())),
        "none" | "minimal" | "low" | "medium" | "high" => Ok(Some(normalized)),
        _ => Err("必须是 none/minimal/low/medium/high 之一".to_string()),
    }
}

pub(crate) fn normalize_model_reasoning_effort(
    name: &str,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    normalize_reasoning_effort(value)
        .map_err(|message| format!("models.{name}.reasoning_effort {message}"))
}

pub(crate) fn validate_model_limits(
    name: &str,
    max_tokens: Option<u64>,
    context_length: Option<u64>,
) -> Result<(), String> {
    if let Some(max_tokens) = max_tokens {
        if max_tokens == 0 {
            return Err(format!("models.{name}.max_tokens 必须大于 0"));
        }
        if max_tokens > crate::llm::MAX_MODEL_MAX_TOKENS {
            return Err(format!(
                "models.{name}.max_tokens 不能超过 {}",
                crate::llm::MAX_MODEL_MAX_TOKENS
            ));
        }
    }
    if let Some(context_length) = context_length {
        if context_length == 0 {
            return Err(format!("models.{name}.context_length 必须大于 0"));
        }
        if context_length > crate::llm::MAX_MODEL_CONTEXT_LENGTH {
            return Err(format!(
                "models.{name}.context_length 不能超过 {}",
                crate::llm::MAX_MODEL_CONTEXT_LENGTH
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_model_tokens_and_effort(
    name: &str,
    max_tokens: Option<u64>,
    context_length: Option<u64>,
    reasoning_effort: Option<&str>,
) -> Result<(), String> {
    validate_model_limits(name, max_tokens, context_length)?;
    if let Some(effort) = reasoning_effort {
        normalize_model_reasoning_effort(name, Some(effort))?;
    }
    Ok(())
}

/// Environment-variable names accepted in `api_key_env` fields. Rejects raw
/// secret values (e.g. keys accidentally pasted into the env-name field).
pub fn is_valid_env_name(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with("sk-") {
        return false;
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn validate_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}

/// Validate an optional URL field. Empty/whitespace values mean "not
/// configured" and are accepted; non-empty values must be http/https URLs.
pub(crate) fn validate_optional_http_url(field: &str, value: Option<&str>) -> Result<(), String> {
    let Some(trimmed) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if !validate_http_url(trimmed) {
        return Err(format!("{field} 不是有效的 http/https URL"));
    }
    Ok(())
}

fn validate_catalog(cfg: &AppConfig) -> Result<(), String> {
    for (name, provider) in &cfg.providers {
        if name.trim().is_empty() {
            return Err("provider 名称不能为空".to_string());
        }
        if provider.base_url.trim().is_empty() {
            return Err(format!("provider {name} 缺少 base_url"));
        }
        if !validate_http_url(&provider.base_url) {
            return Err(format!(
                "provider {name} 的 base_url 不是有效的 http/https URL"
            ));
        }
        if provider.timeout_secs == 0 {
            return Err(format!("provider {name} 的 timeout_secs 必须大于 0"));
        }
    }
    for (name, model) in &cfg.models {
        if name.trim().is_empty() {
            return Err("model 名称不能为空".to_string());
        }
        if model.provider.trim().is_empty() {
            return Err(format!("model {name} 缺少 provider"));
        }
        if !cfg.providers.contains_key(model.provider.trim()) {
            return Err(format!(
                "model {name} 引用了不存在的 provider：{}",
                model.provider
            ));
        }
        if model.model.trim().is_empty() {
            return Err(format!("model {name} 缺少 model 名称"));
        }
        if !model.temperature.is_finite() {
            return Err(format!("model {name} 的 temperature 不是有限数值"));
        }
        validate_model_tokens_and_effort(
            name,
            model.max_tokens,
            model.context_length,
            model.reasoning_effort.as_deref(),
        )?;
        if !model.input_cost_per_1k.is_finite() || model.input_cost_per_1k < 0.0 {
            return Err(format!(
                "model {name} 的 input_cost_per_1k 必须是非负有限数值"
            ));
        }
        if !model.output_cost_per_1k.is_finite() || model.output_cost_per_1k < 0.0 {
            return Err(format!(
                "model {name} 的 output_cost_per_1k 必须是非负有限数值"
            ));
        }
        if model.timeout_secs == 0 {
            return Err(format!("model {name} 的 timeout_secs 必须大于 0"));
        }
    }
    for (name, pool) in &cfg.pools {
        if name.trim().is_empty() {
            return Err("pool 名称不能为空".to_string());
        }
        if pool.members.is_empty() {
            return Err(format!("模型池 {name} 不能为空"));
        }
        for member in &pool.members {
            if member.trim().is_empty() {
                return Err(format!("模型池 {name} 包含空成员"));
            }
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
            if !is_valid_env_name(env) {
                return Err(format!(
                    "provider {name} 的 api_key_env 必须是环境变量名（不能填入密钥本身）"
                ));
            }
        }
    }
    if let Some(env) = cfg.search.api_key_env.as_deref() {
        if !is_valid_env_name(env) {
            return Err("search.api_key_env 必须是环境变量名（不能填入密钥本身）".to_string());
        }
    }
    if let Some(env) = cfg.fingerprint.api_key_env.as_deref() {
        if !is_valid_env_name(env) {
            return Err("fingerprint.api_key_env 必须是环境变量名（不能填入密钥本身）".to_string());
        }
    }
    validate_optional_http_url("search.base_url", cfg.search.base_url.as_deref())?;
    validate_optional_http_url("fingerprint.base_url", cfg.fingerprint.base_url.as_deref())?;
    validate_search_config(&cfg.search)?;
    if !cfg.fingerprint.min_score.is_finite() || !(0.0..=1.0).contains(&cfg.fingerprint.min_score) {
        return Err("fingerprint.min_score 必须在 0 到 1 之间".to_string());
    }
    if cfg.fingerprint.max_candidates == 0 {
        return Err("fingerprint.max_candidates 必须大于 0".to_string());
    }
    if cfg.fingerprint.timeout_secs == 0 {
        return Err("fingerprint.timeout_secs 必须大于 0".to_string());
    }
    if cfg.dialogue.timeout_secs == 0 {
        return Err("dialogue.timeout_secs 必须大于 0".to_string());
    }
    validate_probe_config(&cfg.probe)?;
    Ok(())
}

fn validate_search_config(search: &SearchConfig) -> Result<(), String> {
    if search.timeout_secs == 0 {
        return Err("search.timeout_secs 必须大于 0".to_string());
    }
    if !(1..=20).contains(&search.max_results) {
        return Err("search.max_results 必须在 1 到 20 之间".to_string());
    }
    if !(1..=50).contains(&search.count) {
        return Err("search.count 必须在 1 到 50 之间".to_string());
    }
    Ok(())
}

fn apply_toml(cfg: &mut AppConfig, parsed: TomlConfig) -> Result<(), String> {
    if let Some(bind) = trim_opt(parsed.server.bind) {
        cfg.bind = bind;
    }
    if let Some(dir) = trim_opt(parsed.server.data_dir) {
        cfg.data_dir = PathBuf::from(dir);
    }
    let limits = parsed.limits;
    if let Some(v) = limits.max_workers {
        if v == 0 {
            return Err("limits.max_workers 必须大于 0".to_string());
        }
        cfg.max_workers = v;
    }
    if let Some(v) = limits.max_upload_bytes {
        // 0 means unlimited.
        cfg.max_upload_bytes = v;
    }
    if let Some(v) = limits.max_files {
        if v == 0 {
            return Err("limits.max_files 必须大于 0".to_string());
        }
        cfg.max_files_per_upload = v;
    }
    if let Some(v) = limits.max_tasks_per_round {
        if v == 0 {
            return Err("limits.max_tasks_per_round 必须大于 0".to_string());
        }
        cfg.max_tasks_per_round = v;
    }
    if let Some(v) = limits.max_rounds_per_problem {
        if v == 0 {
            return Err("limits.max_rounds_per_problem 必须大于 0".to_string());
        }
        cfg.max_rounds_per_problem = v;
    }
    if let Some(v) = limits.shell_timeout_secs {
        if v == 0 {
            return Err("limits.shell_timeout_secs 必须大于 0".to_string());
        }
        cfg.shell_timeout_secs = v;
    }
    if let Some(v) = limits.output_limit_bytes {
        if v == 0 {
            return Err("limits.output_limit_bytes 必须大于 0".to_string());
        }
        cfg.output_limit_bytes = v;
    }
    if let Some(v) = limits.max_cost_usd {
        if !v.is_finite() || v < 0.0 {
            return Err("limits.max_cost_usd 必须是非负有限数值".to_string());
        }
        cfg.limits.max_cost_usd = Some(v);
    }
    if let Some(v) = limits.max_wall_seconds {
        cfg.limits.max_wall_seconds = Some(v);
    }
    if let Some(v) = limits.report_batch_wait_ms {
        cfg.report_batch_wait_ms = v;
    }
    if let Some(v) = limits.model_hedge_delay_ms {
        if v > 60_000 {
            return Err("limits.model_hedge_delay_ms 不能超过 60000".to_string());
        }
        cfg.model_hedge_delay_ms = v;
    }

    // Providers first (models reference them).
    let mut providers = BTreeMap::new();
    for (name, raw) in parsed.providers {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("provider 名称不能为空".to_string());
        }
        let kind = ProviderKind::parse(&raw.kind)
            .ok_or_else(|| format!("providers.{name}.kind 非法：{}", raw.kind))?;
        let base_url =
            trim_opt(raw.base_url).ok_or_else(|| format!("providers.{name}.base_url 不能为空"))?;
        if !validate_http_url(&base_url) {
            return Err(format!(
                "providers.{name}.base_url 不是有效的 http/https URL"
            ));
        }
        let timeout_secs = raw.timeout_secs.unwrap_or(60);
        if timeout_secs == 0 {
            return Err(format!("providers.{name}.timeout_secs 必须大于 0"));
        }
        providers.insert(
            name,
            ProviderConfig {
                kind,
                base_url,
                api_key: trim_opt(raw.api_key),
                api_key_env: trim_opt(raw.api_key_env),
                timeout_secs,
            },
        );
    }
    cfg.providers = providers;

    let mut models = BTreeMap::new();
    for (name, raw) in parsed.models {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("model 名称不能为空".to_string());
        }
        let provider =
            trim_opt(raw.provider).ok_or_else(|| format!("models.{name}.provider 不能为空"))?;
        let model = trim_opt(raw.model).ok_or_else(|| format!("models.{name}.model 不能为空"))?;
        let temperature = raw.temperature.unwrap_or(0.1);
        if !temperature.is_finite() {
            return Err(format!("models.{name}.temperature 不是有限数值"));
        }
        validate_model_limits(&name, raw.max_tokens, raw.context_length)?;
        let reasoning_effort =
            normalize_model_reasoning_effort(&name, raw.reasoning_effort.as_deref())?;
        let input_cost = raw.input_cost_per_1k.unwrap_or(0.0);
        let output_cost = raw.output_cost_per_1k.unwrap_or(0.0);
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
        let provider_timeout = cfg
            .providers
            .get(&provider)
            .map(|p| p.timeout_secs)
            .unwrap_or(60);
        let timeout_secs = raw.timeout_secs.unwrap_or(provider_timeout);
        if timeout_secs == 0 {
            return Err(format!("models.{name}.timeout_secs 必须大于 0"));
        }
        models.insert(
            name,
            ModelConfig {
                provider,
                model,
                temperature,
                max_tokens: raw.max_tokens,
                context_length: raw.context_length,
                reasoning_effort,
                input_cost_per_1k: input_cost,
                output_cost_per_1k: output_cost,
                timeout_secs,
            },
        );
    }
    cfg.models = models;

    let mut pools = BTreeMap::new();
    for (name, raw) in parsed.pools {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("pool 名称不能为空".to_string());
        }
        let members_raw = raw
            .members
            .ok_or_else(|| format!("pools.{name}.members 不能为空"))?;
        let mut members = Vec::with_capacity(members_raw.len());
        for member in members_raw {
            let member = member.trim().to_string();
            if member.is_empty() {
                return Err(format!("pools.{name} 包含空成员"));
            }
            members.push(member);
        }
        if members.is_empty() {
            return Err(format!("pools.{name}.members 不能为空"));
        }
        pools.insert(name, PoolConfig { members });
    }
    cfg.pools = pools;

    let roles = parsed.roles;
    cfg.roles = RoleConfig {
        workflow_main: trim_opt(roles.workflow_main),
        exploration: trim_opt(roles.exploration),
        dialogue_organizer: trim_opt(roles.dialogue_organizer),
        dialogue_reasoning: trim_opt(roles.dialogue_reasoning),
        embedding: trim_opt(roles.embedding),
    };

    // Search.
    let search = parsed.search;
    let mut sc = cfg.search.clone();
    if let Some(provider_raw) = search.provider {
        let trimmed = provider_raw.trim();
        if trimmed.is_empty()
            || matches!(
                trimmed.to_ascii_lowercase().as_str(),
                "unconfigured" | "none"
            )
        {
            sc.provider = None;
        } else {
            sc.provider = Some(
                SearchProvider::parse(trimmed)
                    .ok_or_else(|| format!("search.provider 非法：{trimmed}"))?,
            );
        }
    }
    if search.base_url.is_some() {
        sc.base_url = trim_opt(search.base_url);
    }
    if search.api_key.is_some() {
        sc.api_key = trim_opt(search.api_key);
    }
    if search.api_key_env.is_some() {
        sc.api_key_env = trim_opt(search.api_key_env);
    }
    if let Some(timeout) = search.timeout_secs {
        if timeout == 0 {
            return Err("search.timeout_secs 必须大于 0".to_string());
        }
        sc.timeout_secs = timeout;
    }
    if let Some(max_results) = search.max_results {
        sc.max_results = max_results;
    }
    if let Some(count) = search.count {
        sc.count = count;
    } else if let Some(max_results) = search.max_results {
        sc.count = max_results.clamp(1, 50);
    }
    if let Some(need_content) = search.need_content {
        sc.need_content = need_content;
    }
    if search.ori_question.is_some() {
        sc.ori_question = trim_opt(search.ori_question);
    }
    if search.localization.is_some() {
        sc.localization = trim_opt(search.localization);
    }
    cfg.search = sc;

    // Fingerprint.
    let fp = parsed.fingerprint;
    let mut fc = cfg.fingerprint.clone();
    if let Some(mode) = fp.mode.as_deref() {
        if !mode.trim().is_empty() {
            fc.mode = FingerprintMode::parse(mode)
                .ok_or_else(|| format!("fingerprint.mode 非法：{mode}"))?;
        }
    }
    if let Some(path) = trim_opt(fp.kb_path) {
        fc.kb_path = PathBuf::from(path);
    }
    if fp.index_path.is_some() {
        fc.index_path = trim_opt(fp.index_path).map(PathBuf::from);
    }
    if let Some(min_score) = fp.min_score {
        if !min_score.is_finite() || !(0.0..=1.0).contains(&min_score) {
            return Err("fingerprint.min_score 必须在 0 到 1 之间".to_string());
        }
        fc.min_score = min_score;
    }
    if let Some(max_candidates) = fp.max_candidates {
        if max_candidates == 0 {
            return Err("fingerprint.max_candidates 必须大于 0".to_string());
        }
        fc.max_candidates = max_candidates;
    }
    if let Some(fusion) = fp.fusion {
        fc.fusion = fusion;
    }
    if let Some(allowed) = fp.kb_share_allowed {
        fc.kb_share_allowed = allowed;
    }
    if let Some(timeout) = fp.timeout_secs {
        if timeout == 0 {
            return Err("fingerprint.timeout_secs 必须大于 0".to_string());
        }
        fc.timeout_secs = timeout;
    }
    if fp.base_url.is_some() {
        fc.base_url = trim_opt(fp.base_url);
    }
    if fp.model.is_some() {
        fc.model = trim_opt(fp.model);
    }
    if fp.api_key.is_some() {
        fc.api_key = trim_opt(fp.api_key);
    }
    if fp.api_key_env.is_some() {
        fc.api_key_env = trim_opt(fp.api_key_env);
    }
    cfg.fingerprint = fc;

    if let Some(timeout) = parsed.dialogue.timeout_secs {
        if timeout == 0 {
            return Err("dialogue.timeout_secs 必须大于 0".to_string());
        }
        cfg.dialogue.timeout_secs = timeout;
    }

    if let Some(enabled) = parsed.probe.enabled {
        cfg.probe.enabled = enabled;
    }
    if let Some(max_input_chars) = parsed.probe.max_input_chars {
        cfg.probe.max_input_chars = max_input_chars;
    }
    if let Some(timeout) = parsed.probe.timeout_secs {
        cfg.probe.timeout_secs = timeout;
    }
    validate_probe_config(&cfg.probe)?;

    if let Some(enabled) = parsed.embedding_service.auto_start {
        cfg.embedding_service.auto_start = enabled;
    }
    if let Some(python) = trim_opt(parsed.embedding_service.python) {
        cfg.embedding_service.python = Some(PathBuf::from(python));
    }
    if let Some(script) = trim_opt(parsed.embedding_service.script) {
        cfg.embedding_service.script = PathBuf::from(script);
    }
    if let Some(model) = trim_opt(parsed.embedding_service.model) {
        cfg.embedding_service.model = Some(PathBuf::from(model));
    }
    if let Some(timeout) = parsed.embedding_service.startup_timeout_secs {
        if timeout == 0 {
            return Err("embedding_service.startup_timeout_secs 必须大于 0".to_string());
        }
        cfg.embedding_service.startup_timeout_secs = timeout;
    }
    if let Some(log_path) = trim_opt(parsed.embedding_service.log_path) {
        cfg.embedding_service.log_path = Some(PathBuf::from(log_path));
    }

    validate_catalog(cfg)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy env application
// ---------------------------------------------------------------------------

fn materialize_legacy_workflow(cfg: &mut AppConfig) {
    let timeout = cfg.workflow.timeout_secs.max(1);
    let Some(base_url) = non_empty(cfg.workflow.base_url.as_deref()) else {
        return;
    };
    let Some(model_name) = non_empty(cfg.workflow.model.as_deref()) else {
        return;
    };
    cfg.providers.insert(
        "openai-compatible".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base_url.to_string(),
            api_key: non_empty(cfg.workflow.api_key.as_deref()).map(str::to_string),
            api_key_env: None,
            timeout_secs: timeout,
        },
    );
    cfg.models.insert(
        "workflow-main".to_string(),
        ModelConfig {
            provider: "openai-compatible".to_string(),
            model: model_name.to_string(),
            temperature: 0.1,
            max_tokens: None,
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: cfg.workflow.input_cost_per_1k,
            output_cost_per_1k: cfg.workflow.output_cost_per_1k,
            timeout_secs: timeout,
        },
    );
    cfg.pools.insert(
        "workflow-main".to_string(),
        PoolConfig {
            members: vec!["workflow-main".to_string()],
        },
    );
    cfg.roles.workflow_main = Some("workflow-main".to_string());
}

fn materialize_legacy_dialogue(cfg: &mut AppConfig) {
    let Some(base_url) = non_empty(cfg.dialogue.base_url.as_deref()) else {
        return;
    };
    let Some(small) = non_empty(cfg.dialogue.small_model.as_deref()) else {
        return;
    };
    let Some(reasoning) = non_empty(cfg.dialogue.reasoning_model.as_deref()) else {
        return;
    };
    let timeout = cfg.dialogue.timeout_secs.max(1);
    cfg.providers.insert(
        "dialogue-legacy".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base_url.to_string(),
            api_key: non_empty(cfg.dialogue.api_key.as_deref()).map(str::to_string),
            api_key_env: None,
            timeout_secs: timeout,
        },
    );
    cfg.models.insert(
        "dialogue-organizer".to_string(),
        ModelConfig {
            provider: "dialogue-legacy".to_string(),
            model: small.to_string(),
            temperature: 0.2,
            max_tokens: None,
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            timeout_secs: timeout,
        },
    );
    cfg.models.insert(
        "dialogue-reasoning".to_string(),
        ModelConfig {
            provider: "dialogue-legacy".to_string(),
            model: reasoning.to_string(),
            temperature: 0.3,
            max_tokens: None,
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            timeout_secs: timeout,
        },
    );
    cfg.roles.dialogue_organizer = Some("dialogue-organizer".to_string());
    cfg.roles.dialogue_reasoning = Some("dialogue-reasoning".to_string());
}

fn materialize_legacy_embedding(cfg: &mut AppConfig) {
    let Some(base_url) = non_empty(cfg.fingerprint.base_url.as_deref()) else {
        return;
    };
    let Some(model_name) = non_empty(cfg.fingerprint.model.as_deref()) else {
        return;
    };
    let timeout = cfg.fingerprint.timeout_secs.max(1);
    cfg.providers.insert(
        "embedding-provider".to_string(),
        ProviderConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base_url.to_string(),
            api_key: non_empty(cfg.fingerprint.api_key.as_deref()).map(str::to_string),
            api_key_env: non_empty(cfg.fingerprint.api_key_env.as_deref()).map(str::to_string),
            timeout_secs: timeout,
        },
    );
    cfg.models.insert(
        "embedding-model".to_string(),
        ModelConfig {
            provider: "embedding-provider".to_string(),
            model: model_name.to_string(),
            temperature: 0.0,
            max_tokens: None,
            context_length: None,
            reasoning_effort: None,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            timeout_secs: timeout,
        },
    );
    cfg.roles.embedding = Some("embedding-model".to_string());
}

fn first_catalog_target(
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    pools: &BTreeMap<String, PoolConfig>,
    target: &str,
) -> Option<(String, ProviderConfig, String, ModelConfig)> {
    let model_name = if let Some(pool) = pools.get(target) {
        pool.members.first()?.as_str()
    } else {
        target
    };
    let model = models.get(model_name)?;
    let provider = providers.get(model.provider.trim())?;
    Some((
        model.provider.trim().to_string(),
        provider.clone(),
        model_name.to_string(),
        model.clone(),
    ))
}

impl AppConfig {
    /// Refresh legacy views (workflow / dialogue / fingerprint) from the model
    /// catalog after TOML load or config API updates.
    pub fn refresh_derived_views_from_catalog(&mut self) {
        // Workflow view.
        if self.mock_override {
            self.workflow.mode = PlannerMode::Mock;
        } else if let Some(resolved) = self.roles.get(Role::WorkflowMain).and_then(|target| {
            first_catalog_target(&self.providers, &self.models, &self.pools, target)
        }) {
            let (_provider_name, provider, _model_name, model) = resolved;
            self.workflow.mode = PlannerMode::Real;
            self.workflow.base_url = Some(provider.base_url.clone());
            self.workflow.api_key = provider.resolved_api_key();
            self.workflow.model = Some(model.model.clone());
            self.workflow.timeout_secs = model.timeout_secs.max(1);
            self.workflow.input_cost_per_1k = model.input_cost_per_1k;
            self.workflow.output_cost_per_1k = model.output_cost_per_1k;
        } else {
            self.workflow.mode = PlannerMode::Unconfigured;
            self.workflow.base_url = None;
            self.workflow.api_key = None;
            self.workflow.model = None;
        }

        // Dialogue view.
        let organizer = self.roles.get(Role::DialogueOrganizer).and_then(|target| {
            first_catalog_target(&self.providers, &self.models, &self.pools, target)
        });
        let reasoning = self.roles.get(Role::DialogueReasoning).and_then(|target| {
            first_catalog_target(&self.providers, &self.models, &self.pools, target)
        });
        match (&organizer, &reasoning) {
            (Some((_, provider, _, model)), Some((_, _, _, reasoning_model))) => {
                self.dialogue.base_url = Some(provider.base_url.clone());
                self.dialogue.api_key = provider.resolved_api_key();
                self.dialogue.small_model = Some(model.model.clone());
                self.dialogue.reasoning_model = Some(reasoning_model.model.clone());
            }
            _ => {
                self.dialogue.base_url = organizer
                    .as_ref()
                    .map(|(_, provider, _, _)| provider.base_url.clone());
                self.dialogue.api_key = organizer
                    .as_ref()
                    .and_then(|(_, provider, _, _)| provider.resolved_api_key());
                self.dialogue.small_model = organizer
                    .as_ref()
                    .map(|(_, _, _, model)| model.model.clone());
                self.dialogue.reasoning_model = reasoning
                    .as_ref()
                    .map(|(_, _, _, model)| model.model.clone());
            }
        }

        // Fingerprint embedding view (derived only when embedding is active).
        if matches!(
            self.fingerprint.mode,
            FingerprintMode::Embedding | FingerprintMode::LocalModel
        ) {
            if let Some((_, provider, _, model)) =
                self.roles.get(Role::Embedding).and_then(|target| {
                    first_catalog_target(&self.providers, &self.models, &self.pools, target)
                })
            {
                if non_empty(self.fingerprint.base_url.as_deref()).is_none() {
                    self.fingerprint.base_url = Some(provider.base_url.clone());
                }
                if non_empty(self.fingerprint.model.as_deref()).is_none() {
                    self.fingerprint.model = Some(model.model.clone());
                }
                if non_empty(self.fingerprint.api_key.as_deref()).is_none()
                    && non_empty(self.fingerprint.api_key_env.as_deref()).is_none()
                {
                    self.fingerprint.api_key = provider.api_key.clone();
                    self.fingerprint.api_key_env = provider.api_key_env.clone();
                }
            }
        }
    }

    /// Legacy environment-only loader (no TOML file is read). Kept for
    /// backwards compatibility with existing tests and scripts.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        let env = EnvValues::collect();
        apply_common_env(&mut cfg, &env);

        // Workflow / main model.
        let wf = &mut cfg.workflow;
        wf.base_url = env.workflow_base_url.clone();
        wf.api_key = env.workflow_api_key.clone();
        wf.model = env.workflow_model.clone();
        wf.timeout_secs = env.workflow_timeout_secs.unwrap_or(60).max(1);
        wf.input_cost_per_1k = env.workflow_input_cost.unwrap_or(0.0);
        wf.output_cost_per_1k = env.workflow_output_cost.unwrap_or(0.0);
        wf.mock_cost_per_call_usd = env.mock_call_cost.unwrap_or(0.0);
        let has_wf_real =
            non_empty(wf.base_url.as_deref()).is_some() && non_empty(wf.model.as_deref()).is_some();
        wf.mode = match env.workflow_mode.as_deref() {
            Some("mock") => {
                cfg.mock_override = true;
                PlannerMode::Mock
            }
            Some("real") => {
                if has_wf_real {
                    PlannerMode::Real
                } else {
                    PlannerMode::Unconfigured
                }
            }
            Some("unconfigured") | Some("none") => PlannerMode::Unconfigured,
            Some(other) => {
                eprintln!("警告: 未知的 BATON_WORKFLOW_MODE={other}，按未配置处理");
                PlannerMode::Unconfigured
            }
            None => {
                if has_wf_real {
                    PlannerMode::Real
                } else {
                    PlannerMode::Unconfigured
                }
            }
        };
        if non_empty(cfg.workflow.base_url.as_deref()).is_some()
            && non_empty(cfg.workflow.model.as_deref()).is_some()
        {
            materialize_legacy_workflow(&mut cfg);
        }

        // Fingerprint.
        let fp = &mut cfg.fingerprint;
        fp.mode = parse_legacy_fingerprint_mode(env.fingerprint_mode.as_deref());
        fp.base_url = env.fingerprint_base_url.clone();
        fp.api_key = env.fingerprint_api_key.clone();
        fp.api_key_env = env.fingerprint_api_key_env.clone();
        fp.model = env.fingerprint_model.clone();
        fp.timeout_secs = env.fingerprint_timeout_secs.unwrap_or(30).max(1);
        if let Some(path) = &env.fingerprint_kb {
            fp.kb_path = PathBuf::from(path);
        }
        fp.index_path = env.fingerprint_index.clone().map(PathBuf::from);
        fp.min_score = env.fingerprint_min_score.unwrap_or(0.28);
        fp.max_candidates = env.fingerprint_max_candidates.unwrap_or(3).max(1);
        fp.fusion = env.fingerprint_fusion.unwrap_or(false);
        fp.kb_share_allowed = env.fingerprint_kb_share_allowed.unwrap_or(false);
        if matches!(
            fp.mode,
            FingerprintMode::Embedding | FingerprintMode::LocalModel
        ) && non_empty(fp.base_url.as_deref()).is_some()
            && non_empty(fp.model.as_deref()).is_some()
        {
            materialize_legacy_embedding(&mut cfg);
        }

        // Search.
        let sc = &mut cfg.search;
        sc.provider = env
            .search_provider
            .as_deref()
            .and_then(SearchProvider::parse);
        if env.search_provider.is_some() && sc.provider.is_none() {
            eprintln!("警告: 未知的 BATON_SEARCH_PROVIDER，搜索模块将保持未配置");
        }
        sc.base_url = env.search_base_url.clone();
        sc.api_key = env.search_api_key.clone();
        sc.api_key_env = env.search_api_key_env.clone();
        sc.timeout_secs = env.search_timeout_secs.unwrap_or(15).max(1);
        sc.max_results = env.search_max_results.unwrap_or(6).clamp(1, 20);
        sc.count = env.search_count.unwrap_or(sc.max_results).clamp(1, 50);
        sc.need_content = env.search_need_content.unwrap_or(false);
        sc.ori_question = env.search_ori_question.clone();
        sc.localization = env.search_localization.clone();

        // Dialogue.
        let dg = &mut cfg.dialogue;
        dg.base_url = env.dialogue_base_url.clone();
        dg.api_key = env.dialogue_api_key.clone();
        dg.small_model = env.dialogue_small_model.clone();
        dg.reasoning_model = env.dialogue_reasoning_model.clone();
        dg.timeout_secs = env.dialogue_timeout_secs.unwrap_or(60).max(1);
        if dg.is_configured() {
            materialize_legacy_dialogue(&mut cfg);
            cfg.legacy_endpoint_style = true;
        }
        cfg.probe.enabled = env.probe_enabled.unwrap_or(false);
        cfg.probe.max_input_chars = env
            .probe_max_input_chars
            .unwrap_or(6000)
            .clamp(PROBE_MAX_INPUT_CHARS_MIN, PROBE_MAX_INPUT_CHARS_MAX);
        cfg.probe.timeout_secs = env.probe_timeout_secs.unwrap_or(60).max(1);

        cfg
    }

    /// Load configuration, reading TOML from `config_path` (or the default /
    /// `BATON_CONFIG` path) when the file exists and applying `BATON_*`
    /// environment overrides on top. Invalid TOML is reported to stderr and
    /// ignored (the environment/default configuration is used instead).
    pub fn load(config_path: Option<PathBuf>) -> Self {
        let resolved = resolve_config_path(config_path);
        match Self::try_load(Some(resolved.clone())) {
            Ok(cfg) => cfg,
            Err(error) => {
                eprintln!(
                    "警告：读取配置文件失败（{}）：{error}；已忽略配置文件",
                    resolved.display()
                );
                let mut cfg = Self::from_env();
                cfg.config_path = Some(resolved.clone());
                cfg.config_exists = resolved.is_file();
                cfg
            }
        }
    }

    /// Strict variant of [`AppConfig::load`] used by the CLI entry point:
    /// invalid TOML or invalid configuration is returned as an error.
    pub fn try_load(config_path: Option<PathBuf>) -> Result<Self, String> {
        let resolved = resolve_config_path(config_path);
        let mut cfg = Self {
            config_path: Some(resolved.clone()),
            config_exists: resolved.is_file(),
            ..Self::default()
        };

        if resolved.is_file() {
            let text = std::fs::read_to_string(&resolved)
                .map_err(|err| format!("无法读取 {}：{err}", resolved.display()))?;
            let parsed: TomlConfig = toml::from_str(&text)
                .map_err(|err| format!("配置文件格式错误（{}）：{err}", resolved.display()))?;
            apply_toml(&mut cfg, parsed)?;
            cfg.refresh_derived_views_from_catalog();
        }

        let env = EnvValues::collect();
        apply_common_env(&mut cfg, &env);

        // ---- Workflow env overrides -------------------------------------
        if env.workflow_input_cost.is_some() {
            cfg.workflow.input_cost_per_1k = env
                .workflow_input_cost
                .unwrap_or(cfg.workflow.input_cost_per_1k);
        }
        if env.workflow_output_cost.is_some() {
            cfg.workflow.output_cost_per_1k = env
                .workflow_output_cost
                .unwrap_or(cfg.workflow.output_cost_per_1k);
        }
        if env.workflow_timeout_secs.is_some() {
            cfg.workflow.timeout_secs = env.workflow_timeout_secs.unwrap_or(60).max(1);
        }
        if env.mock_call_cost.is_some() {
            cfg.workflow.mock_cost_per_call_usd = env.mock_call_cost.unwrap_or(0.0);
        }

        let workflow_endpoint_env = env.has_workflow_endpoint();
        let workflow_value_env = env.workflow_timeout_secs.is_some()
            || env.workflow_input_cost.is_some()
            || env.workflow_output_cost.is_some();
        if workflow_endpoint_env {
            if let Some(value) = env.workflow_base_url.clone() {
                cfg.workflow.base_url = Some(value);
            }
            if let Some(value) = env.workflow_api_key.clone() {
                cfg.workflow.api_key = Some(value);
            }
            if let Some(value) = env.workflow_model.clone() {
                cfg.workflow.model = Some(value);
            }
            let has_real = non_empty(cfg.workflow.base_url.as_deref()).is_some()
                && non_empty(cfg.workflow.model.as_deref()).is_some();
            cfg.workflow.mode = match env.workflow_mode.as_deref() {
                Some("mock") => {
                    cfg.mock_override = true;
                    PlannerMode::Mock
                }
                Some("real") => {
                    if has_real {
                        PlannerMode::Real
                    } else {
                        PlannerMode::Unconfigured
                    }
                }
                Some("unconfigured") | Some("none") => PlannerMode::Unconfigured,
                Some(other) => {
                    eprintln!("警告: 未知的 BATON_WORKFLOW_MODE={other}，按未配置处理");
                    PlannerMode::Unconfigured
                }
                None => {
                    if has_real {
                        PlannerMode::Real
                    } else {
                        PlannerMode::Unconfigured
                    }
                }
            };
            if has_real {
                materialize_legacy_workflow(&mut cfg);
            }
        } else {
            if let Some(mode) = env.workflow_mode.as_deref() {
                cfg.workflow.mode = match mode {
                    "mock" => {
                        cfg.mock_override = true;
                        PlannerMode::Mock
                    }
                    "real" => {
                        if non_empty(cfg.workflow.base_url.as_deref()).is_some()
                            && non_empty(cfg.workflow.model.as_deref()).is_some()
                        {
                            PlannerMode::Real
                        } else {
                            PlannerMode::Unconfigured
                        }
                    }
                    "unconfigured" | "none" => PlannerMode::Unconfigured,
                    other => {
                        eprintln!("警告: 未知的 BATON_WORKFLOW_MODE={other}，按未配置处理");
                        PlannerMode::Unconfigured
                    }
                };
            }
            if workflow_value_env
                && non_empty(cfg.workflow.base_url.as_deref()).is_some()
                && non_empty(cfg.workflow.model.as_deref()).is_some()
            {
                materialize_legacy_workflow(&mut cfg);
            }
        }

        // ---- Dialogue env overrides -------------------------------------
        if env.has_dialogue_any() {
            if env.has_dialogue_endpoint() {
                if let Some(value) = env.dialogue_base_url.clone() {
                    cfg.dialogue.base_url = Some(value);
                }
                if let Some(value) = env.dialogue_api_key.clone() {
                    cfg.dialogue.api_key = Some(value);
                }
                if let Some(value) = env.dialogue_small_model.clone() {
                    cfg.dialogue.small_model = Some(value);
                }
                if let Some(value) = env.dialogue_reasoning_model.clone() {
                    cfg.dialogue.reasoning_model = Some(value);
                }
            }
            if let Some(timeout) = env.dialogue_timeout_secs {
                cfg.dialogue.timeout_secs = timeout.max(1);
            }
            if cfg.dialogue.is_configured() {
                materialize_legacy_dialogue(&mut cfg);
                if env.has_dialogue_endpoint() {
                    cfg.legacy_endpoint_style = true;
                }
            } else if env.has_dialogue_endpoint() {
                // Incomplete explicit override: dialogue is unconfigured until
                // the missing fields are supplied.
                cfg.roles.dialogue_organizer = None;
                cfg.roles.dialogue_reasoning = None;
                cfg.legacy_endpoint_style = false;
            }
        } else {
            cfg.dialogue.timeout_secs = cfg.dialogue.timeout_secs.max(1);
        }

        // ---- Fingerprint env overrides ----------------------------------
        if env.has_fingerprint_any() {
            if let Some(mode) = env.fingerprint_mode.as_deref() {
                cfg.fingerprint.mode = parse_legacy_fingerprint_mode(Some(mode));
            }
            if let Some(value) = env.fingerprint_base_url.clone() {
                cfg.fingerprint.base_url = Some(value);
            }
            if let Some(value) = env.fingerprint_api_key.clone() {
                cfg.fingerprint.api_key = Some(value);
            }
            if let Some(value) = env.fingerprint_api_key_env.clone() {
                cfg.fingerprint.api_key_env = Some(value);
            }
            if let Some(value) = env.fingerprint_model.clone() {
                cfg.fingerprint.model = Some(value);
            }
            if let Some(timeout) = env.fingerprint_timeout_secs {
                cfg.fingerprint.timeout_secs = timeout.max(1);
            }
            if let Some(path) = env.fingerprint_kb.clone() {
                cfg.fingerprint.kb_path = PathBuf::from(path);
            }
            if let Some(path) = env.fingerprint_index.clone() {
                cfg.fingerprint.index_path = Some(PathBuf::from(path));
            }
            if let Some(min_score) = env.fingerprint_min_score {
                cfg.fingerprint.min_score = min_score;
            }
            if let Some(max_candidates) = env.fingerprint_max_candidates {
                cfg.fingerprint.max_candidates = max_candidates.max(1);
            }
            if let Some(fusion) = env.fingerprint_fusion {
                cfg.fingerprint.fusion = fusion;
            }
            if let Some(allowed) = env.fingerprint_kb_share_allowed {
                cfg.fingerprint.kb_share_allowed = allowed;
            }
            if env.has_fingerprint_endpoint()
                && matches!(
                    cfg.fingerprint.mode,
                    FingerprintMode::Embedding | FingerprintMode::LocalModel
                )
                && non_empty(cfg.fingerprint.base_url.as_deref()).is_some()
                && non_empty(cfg.fingerprint.model.as_deref()).is_some()
            {
                materialize_legacy_embedding(&mut cfg);
            }
        }

        // ---- Search env overrides ---------------------------------------
        if env.search_provider.is_some() {
            cfg.search.provider = env
                .search_provider
                .as_deref()
                .and_then(SearchProvider::parse);
            if cfg.search.provider.is_none() {
                eprintln!("警告: 未知的 BATON_SEARCH_PROVIDER，搜索模块将保持未配置");
            }
        }
        if let Some(value) = env.search_base_url.clone() {
            cfg.search.base_url = Some(value);
        }
        if let Some(value) = env.search_api_key.clone() {
            cfg.search.api_key = Some(value);
        }
        if let Some(value) = env.search_api_key_env.clone() {
            cfg.search.api_key_env = Some(value);
        }
        if let Some(timeout) = env.search_timeout_secs {
            cfg.search.timeout_secs = timeout.max(1);
        }
        if let Some(max_results) = env.search_max_results {
            cfg.search.max_results = max_results.clamp(1, 20);
            if env.search_count.is_none() {
                cfg.search.count = cfg.search.max_results.clamp(1, 50);
            }
        }
        if let Some(count) = env.search_count {
            cfg.search.count = count.clamp(1, 50);
        }
        if let Some(need_content) = env.search_need_content {
            cfg.search.need_content = need_content;
        }
        if let Some(value) = env.search_ori_question.clone() {
            cfg.search.ori_question = Some(value);
        }
        if let Some(value) = env.search_localization.clone() {
            cfg.search.localization = Some(value);
        }

        validate_catalog(&cfg)?;
        Ok(cfg)
    }

    /// Explicit offline mock mode (used by `--mock` and `--demo`).
    pub fn enable_mock(&mut self) {
        self.workflow.mode = PlannerMode::Mock;
        self.mock_override = true;
    }

    pub fn for_tests(data_dir: PathBuf) -> Self {
        let config_path = data_dir.join("config.toml");
        let mut cfg = Self {
            data_dir,
            config_path: Some(config_path),
            ..Default::default()
        };
        cfg.workflow.mode = PlannerMode::Mock;
        cfg
    }

    /// Effective catalog after folding legacy env/legacy test configs into the
    /// unified provider/model/pool/role maps.
    pub fn effective_router(&self) -> ModelRouter {
        let mut providers = self.providers.clone();
        let mut models = self.models.clone();
        let mut pools = self.pools.clone();
        let mut roles = self.roles.clone();

        if roles.get(Role::WorkflowMain).is_none() {
            if let (Some(base_url), Some(model_name)) = (
                non_empty(self.workflow.base_url.as_deref()),
                non_empty(self.workflow.model.as_deref()),
            ) {
                let timeout = self.workflow.timeout_secs.max(1);
                providers.insert(
                    "openai-compatible".to_string(),
                    ProviderConfig {
                        kind: ProviderKind::OpenAiCompatible,
                        base_url: base_url.to_string(),
                        api_key: non_empty(self.workflow.api_key.as_deref()).map(str::to_string),
                        api_key_env: None,
                        timeout_secs: timeout,
                    },
                );
                models.insert(
                    "workflow-main".to_string(),
                    ModelConfig {
                        provider: "openai-compatible".to_string(),
                        model: model_name.to_string(),
                        temperature: 0.1,
                        max_tokens: None,
                        context_length: None,
                        reasoning_effort: None,
                        input_cost_per_1k: self.workflow.input_cost_per_1k,
                        output_cost_per_1k: self.workflow.output_cost_per_1k,
                        timeout_secs: timeout,
                    },
                );
                pools.insert(
                    "workflow-main".to_string(),
                    PoolConfig {
                        members: vec!["workflow-main".to_string()],
                    },
                );
                roles.workflow_main = Some("workflow-main".to_string());
            }
        }
        if roles.get(Role::DialogueOrganizer).is_none()
            && roles.get(Role::DialogueReasoning).is_none()
            && self.dialogue.is_configured()
        {
            let timeout = self.dialogue.timeout_secs.max(1);
            if let Some(base_url) = non_empty(self.dialogue.base_url.as_deref()) {
                providers.insert(
                    "dialogue-legacy".to_string(),
                    ProviderConfig {
                        kind: ProviderKind::OpenAiCompatible,
                        base_url: base_url.to_string(),
                        api_key: non_empty(self.dialogue.api_key.as_deref()).map(str::to_string),
                        api_key_env: None,
                        timeout_secs: timeout,
                    },
                );
            }
            if let Some(small) = non_empty(self.dialogue.small_model.as_deref()) {
                models.insert(
                    "dialogue-organizer".to_string(),
                    ModelConfig {
                        provider: "dialogue-legacy".to_string(),
                        model: small.to_string(),
                        temperature: 0.2,
                        max_tokens: None,
                        context_length: None,
                        reasoning_effort: None,
                        input_cost_per_1k: 0.0,
                        output_cost_per_1k: 0.0,
                        timeout_secs: timeout,
                    },
                );
                roles.dialogue_organizer = Some("dialogue-organizer".to_string());
            }
            if let Some(reasoning) = non_empty(self.dialogue.reasoning_model.as_deref()) {
                models.insert(
                    "dialogue-reasoning".to_string(),
                    ModelConfig {
                        provider: "dialogue-legacy".to_string(),
                        model: reasoning.to_string(),
                        temperature: 0.3,
                        max_tokens: None,
                        context_length: None,
                        reasoning_effort: None,
                        input_cost_per_1k: 0.0,
                        output_cost_per_1k: 0.0,
                        timeout_secs: timeout,
                    },
                );
                roles.dialogue_reasoning = Some("dialogue-reasoning".to_string());
            }
        }
        if roles.get(Role::Embedding).is_none()
            && matches!(
                self.fingerprint.mode,
                FingerprintMode::Embedding | FingerprintMode::LocalModel
            )
        {
            if let (Some(base_url), Some(model_name)) = (
                non_empty(self.fingerprint.base_url.as_deref()),
                non_empty(self.fingerprint.model.as_deref()),
            ) {
                let timeout = self.fingerprint.timeout_secs.max(1);
                providers.insert(
                    "embedding-provider".to_string(),
                    ProviderConfig {
                        kind: ProviderKind::OpenAiCompatible,
                        base_url: base_url.to_string(),
                        api_key: non_empty(self.fingerprint.api_key.as_deref()).map(str::to_string),
                        api_key_env: non_empty(self.fingerprint.api_key_env.as_deref())
                            .map(str::to_string),
                        timeout_secs: timeout,
                    },
                );
                models.insert(
                    "embedding-model".to_string(),
                    ModelConfig {
                        provider: "embedding-provider".to_string(),
                        model: model_name.to_string(),
                        temperature: 0.0,
                        max_tokens: None,
                        context_length: None,
                        reasoning_effort: None,
                        input_cost_per_1k: 0.0,
                        output_cost_per_1k: 0.0,
                        timeout_secs: timeout,
                    },
                );
                roles.embedding = Some("embedding-model".to_string());
            }
        }
        ModelRouter::new(providers, models, pools, roles)
            .with_hedge_delay_ms(self.model_hedge_delay_ms)
    }

    /// Whether both dialogue roles are explicitly mapped (catalog/TOML or
    /// materialized legacy env) to resolvable targets.
    ///
    /// Legacy configs mutated directly in tests (`cfg.dialogue.*` with no
    /// catalog roles) intentionally return false so the historical dialogue
    /// endpoint normalization is preserved.
    pub fn dialogue_roles_configured(&self) -> bool {
        if self.roles.get(Role::DialogueOrganizer).is_none()
            || self.roles.get(Role::DialogueReasoning).is_none()
        {
            return false;
        }
        let router = self.effective_router();
        router.resolve_role(Role::DialogueOrganizer).is_ok()
            && router.resolve_role(Role::DialogueReasoning).is_ok()
    }

    /// Config file write target: loaded path or the default path.
    pub fn config_file_path(&self) -> PathBuf {
        self.config_path.clone().unwrap_or_else(default_config_path)
    }
}

/// Check whether a config path can be written (existing file or nearest
/// existing parent directory).
pub fn config_path_writable(path: &Path) -> bool {
    #[cfg(unix)]
    fn access_writable(target: &Path) -> bool {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(cpath) = CString::new(target.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: cpath is a valid NUL-terminated path; access only reads it.
        unsafe { libc::access(cpath.as_ptr(), libc::W_OK) == 0 }
    }
    #[cfg(not(unix))]
    fn access_writable(target: &Path) -> bool {
        std::fs::metadata(target)
            .map(|meta| !meta.permissions().readonly())
            .unwrap_or(false)
    }

    if path.exists() {
        return path.is_file() && access_writable(path);
    }
    let mut current = path.parent();
    while let Some(dir) = current {
        if dir.as_os_str().is_empty() {
            current = None;
            continue;
        }
        if dir.exists() {
            return dir.is_dir() && access_writable(dir);
        }
        current = dir.parent();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_provider_parsing() {
        assert_eq!(
            SearchProvider::parse("SearXNG"),
            Some(SearchProvider::Searxng)
        );
        assert_eq!(
            SearchProvider::parse("ddg"),
            Some(SearchProvider::DuckDuckGo)
        );
        assert_eq!(
            SearchProvider::parse("deepseek"),
            Some(SearchProvider::DeepSeek)
        );
        assert_eq!(SearchProvider::parse("nope"), None);
    }

    #[test]
    fn report_batch_wait_ms_default_env_and_toml_override() {
        assert_eq!(DEFAULT_REPORT_BATCH_WAIT_MS, 3_000);
        assert_eq!(AppConfig::default().report_batch_wait_ms, 3_000);
        assert_eq!(
            AppConfig::for_tests(PathBuf::from("data")).report_batch_wait_ms,
            3_000
        );

        // Legacy env override (including 0 = disabled) via the shared env layer.
        let env = EnvValues {
            report_batch_wait_ms: Some(250),
            ..EnvValues::default()
        };
        let mut cfg = AppConfig::default();
        apply_common_env(&mut cfg, &env);
        assert_eq!(cfg.report_batch_wait_ms, 250);
        let env = EnvValues {
            report_batch_wait_ms: Some(0),
            ..EnvValues::default()
        };
        apply_common_env(&mut cfg, &env);
        assert_eq!(cfg.report_batch_wait_ms, 0);

        // TOML `[limits] report_batch_wait_ms = 0` disables batching.
        let parsed: TomlConfig =
            toml::from_str("[limits]\nreport_batch_wait_ms = 1200\n").expect("parse TOML");
        let mut cfg = AppConfig::default();
        apply_toml(&mut cfg, parsed).expect("apply TOML");
        assert_eq!(cfg.report_batch_wait_ms, 1200);
    }

    #[test]
    fn max_upload_bytes_defaults_to_unlimited_and_accepts_zero_overrides() {
        assert_eq!(DEFAULT_MAX_UPLOAD_BYTES, 0);
        assert_eq!(AppConfig::default().max_upload_bytes, 0);
        assert_eq!(
            AppConfig::for_tests(PathBuf::from("data")).max_upload_bytes,
            0
        );
        assert_eq!(
            AppConfig::default().probe_in_memory_limit_bytes,
            PROBE_IN_MEMORY_LIMIT_BYTES
        );

        // Env: 0 means unlimited, a positive value sets an explicit limit.
        let env_zero = EnvValues {
            max_upload_bytes: Some(0),
            ..EnvValues::default()
        };
        let mut cfg = AppConfig::default();
        apply_common_env(&mut cfg, &env_zero);
        assert_eq!(cfg.max_upload_bytes, 0);
        let env_limit = EnvValues {
            max_upload_bytes: Some(4096),
            ..EnvValues::default()
        };
        apply_common_env(&mut cfg, &env_limit);
        assert_eq!(cfg.max_upload_bytes, 4096);

        // TOML: 0 means unlimited and is no longer rejected; positive kept.
        let parsed_zero: TomlConfig =
            toml::from_str("[limits]\nmax_upload_bytes = 0\n").expect("parse TOML");
        let mut cfg_zero = AppConfig::default();
        apply_toml(&mut cfg_zero, parsed_zero).expect("0 must be accepted");
        assert_eq!(cfg_zero.max_upload_bytes, 0);
        let parsed_limit: TomlConfig =
            toml::from_str("[limits]\nmax_upload_bytes = 8192\n").expect("parse TOML");
        let mut cfg_limit = AppConfig::default();
        apply_toml(&mut cfg_limit, parsed_limit).expect("positive limit");
        assert_eq!(cfg_limit.max_upload_bytes, 8192);
    }

    #[test]
    fn fingerprint_fusion_defaults_false_and_parses_toml_true() {
        assert!(!AppConfig::default().fingerprint.fusion);
        let parsed: TomlConfig =
            toml::from_str("[fingerprint]\nfusion = true\n").expect("parse TOML");
        let mut cfg = AppConfig::default();
        apply_toml(&mut cfg, parsed).expect("apply TOML");
        assert!(cfg.fingerprint.fusion);
    }

    #[test]
    fn fake_markers_are_parsed() {
        let markers = parse_markers(Some(" A_MARKER, B_MARKER ".into()));
        assert_eq!(
            markers,
            vec!["A_MARKER".to_string(), "B_MARKER".to_string()]
        );

        let multiline = parse_markers(Some(
            " A_MARKER, B_MARKER ,A_MARKER；C_MARKER;\r\nD_MARKER，\n\n ,  ".into(),
        ));
        assert_eq!(
            multiline,
            vec![
                "A_MARKER".to_string(),
                "B_MARKER".to_string(),
                "C_MARKER".to_string(),
                "D_MARKER".to_string(),
            ],
            "markers split on comma/semicolon/newline variants, trimmed, deduped in order"
        );
        assert_eq!(parse_markers(None), Vec::<String>::new());
        assert_eq!(
            parse_markers(Some(" ;；,\r\n ".into())),
            Vec::<String>::new()
        );
    }

    #[test]
    fn legacy_tool_sections_in_config_toml_are_ignored() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("config.toml");
        let toml = r#"
[tool_settings]
disabled = ["dialogue"]

[custom_tools.checksec]
title = "Legacy"
description = "Legacy"
command = "echo hi"
"#;
        std::fs::write(&path, toml).expect("write config");
        let cfg = AppConfig::try_load(Some(path)).expect("config should load");
        // Tool configuration now lives in tools.toml / ssh_hosts.toml.
        assert!(cfg.config_path.is_some());
        assert!(cfg.search.provider.is_none());
    }
    #[test]
    fn model_hedge_delay_ms_default_env_and_toml_override() {
        assert_eq!(DEFAULT_MODEL_HEDGE_DELAY_MS, 8_000);
        assert_eq!(AppConfig::default().model_hedge_delay_ms, 8_000);
        assert_eq!(
            AppConfig::default().effective_router().hedge_delay_ms(),
            8_000
        );

        let env = EnvValues {
            model_hedge_delay_ms: Some(250),
            ..EnvValues::default()
        };
        let mut cfg = AppConfig::default();
        apply_common_env(&mut cfg, &env);
        assert_eq!(cfg.model_hedge_delay_ms, 250);

        let env_disabled = EnvValues {
            model_hedge_delay_ms: Some(0),
            ..EnvValues::default()
        };
        let mut cfg_zero = AppConfig::default();
        apply_common_env(&mut cfg_zero, &env_disabled);
        assert_eq!(cfg_zero.model_hedge_delay_ms, 0);
        assert_eq!(cfg_zero.effective_router().hedge_delay_ms(), 0);

        let parsed: TomlConfig =
            toml::from_str("[limits]\nmodel_hedge_delay_ms = 1200\n").expect("parse TOML");
        let mut cfg_toml = AppConfig::default();
        apply_toml(&mut cfg_toml, parsed).expect("apply TOML");
        assert_eq!(cfg_toml.model_hedge_delay_ms, 1200);

        let parsed_bad: TomlConfig =
            toml::from_str("[limits]\nmodel_hedge_delay_ms = 60001\n").expect("parse TOML");
        let mut cfg_bad = AppConfig::default();
        assert!(apply_toml(&mut cfg_bad, parsed_bad).is_err());
    }

    #[test]
    fn reasoning_effort_normalization_accepts_aliases_and_rejects_unknown() {
        assert_eq!(normalize_reasoning_effort(None).unwrap(), None);
        assert_eq!(normalize_reasoning_effort(Some(" ")).unwrap(), None);
        assert_eq!(normalize_reasoning_effort(Some("AUTO")).unwrap(), None);
        assert_eq!(normalize_reasoning_effort(Some("default")).unwrap(), None);
        assert_eq!(
            normalize_reasoning_effort(Some(" Off "))
                .unwrap()
                .as_deref(),
            Some("none")
        );
        for (raw, expected) in [
            ("none", "none"),
            ("Minimal", "minimal"),
            ("LOW", "low"),
            (" medium ", "medium"),
            ("HIGH", "high"),
        ] {
            let normalized = normalize_reasoning_effort(Some(raw)).expect("valid effort");
            assert_eq!(normalized.as_deref(), Some(expected), "{raw}");
        }
        assert!(normalize_reasoning_effort(Some("extreme")).is_err());
    }

    #[test]
    fn toml_model_context_and_reasoning_fields_load_and_normalize() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[providers.p]
base_url = "http://127.0.0.1:1234/v1"

[models.legacy]
provider = "p"
model = "old-model"

[models.tuned]
provider = "p"
model = "new-model"
temperature = 0.2
max_tokens = 4096
context_length = 8000
reasoning_effort = " HIGH "
"#,
        )
        .expect("write config");
        let cfg = AppConfig::try_load(Some(path)).expect("load config");
        let legacy = cfg.models.get("legacy").expect("legacy model");
        assert_eq!(legacy.context_length, None);
        assert_eq!(legacy.reasoning_effort, None);
        let tuned = cfg.models.get("tuned").expect("tuned model");
        assert_eq!(tuned.max_tokens, Some(4096));
        assert_eq!(tuned.context_length, Some(8000));
        assert_eq!(tuned.reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn toml_model_rejects_invalid_context_reasoning_and_max_tokens() {
        for (line, needle) in [
            ("context_length = 0", "models.m1.context_length 必须大于 0"),
            (
                "context_length = 10000001",
                "models.m1.context_length 不能超过 10000000",
            ),
            ("max_tokens = 0", "models.m1.max_tokens 必须大于 0"),
            (
                "max_tokens = 1000001",
                "models.m1.max_tokens 不能超过 1000000",
            ),
            (
                "reasoning_effort = \"extreme\"",
                "models.m1.reasoning_effort 必须是 none/minimal/low/medium/high 之一",
            ),
        ] {
            let dir = tempfile::TempDir::new().expect("tempdir");
            let path = dir.path().join("config.toml");
            let text = format!(
                "[providers.p]\nbase_url = \"http://127.0.0.1:1234/v1\"\n[models.m1]\nprovider = \"p\"\nmodel = \"m\"\n{line}\n"
            );
            std::fs::write(&path, text).expect("write config");
            let error = AppConfig::try_load(Some(path)).expect_err(line);
            assert!(error.contains(needle), "{line}: {error}");
        }
    }

    #[test]
    fn validate_catalog_rejects_invalid_search_and_fingerprint_base_urls() {
        let mut cfg = AppConfig::default();
        cfg.search.base_url = Some("not a url".to_string());
        let error = validate_catalog(&cfg).expect_err("invalid search base_url");
        assert!(error.contains("search.base_url"), "{error}");
        cfg.search.base_url = Some("https://search.example.invalid".to_string());
        validate_catalog(&cfg).expect("valid search base_url");
        cfg.search.base_url = None;
        validate_catalog(&cfg).expect("absent search base_url");

        let mut cfg = AppConfig::default();
        cfg.fingerprint.base_url = Some("ftp://embed.example.invalid".to_string());
        let error = validate_catalog(&cfg).expect_err("invalid fingerprint base_url");
        assert!(error.contains("fingerprint.base_url"), "{error}");
        cfg.fingerprint.base_url = Some("http://127.0.0.1:9000/v1".to_string());
        validate_catalog(&cfg).expect("valid fingerprint base_url");
        cfg.fingerprint.base_url = Some("  ".to_string());
        validate_catalog(&cfg).expect("blank fingerprint base_url treated as unset");

        // TOML loading rejects the same invalid URLs.
        for (section, value, needle) in [
            ("search", "ftp://bad", "search.base_url"),
            ("fingerprint", "javascript:alert(1)", "fingerprint.base_url"),
        ] {
            let dir = tempfile::TempDir::new().expect("tempdir");
            let path = dir.path().join("config.toml");
            std::fs::write(&path, format!("[{section}]\nbase_url = \"{value}\"\n"))
                .expect("write config");
            let error = AppConfig::try_load(Some(path)).expect_err("invalid URL");
            assert!(error.contains(needle), "{section}: {error}");
        }
    }
}
