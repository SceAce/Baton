//! Runtime configuration, parsed from environment variables with explicit CLI
//! overrides applied in `main.rs`.

use crate::types::{
    PlannerMode, DEFAULT_MAX_FILES_PER_UPLOAD, DEFAULT_MAX_ROUNDS_PER_PROBLEM,
    DEFAULT_MAX_TASKS_PER_ROUND, DEFAULT_MAX_UPLOAD_BYTES, DEFAULT_MAX_WORKERS,
    DEFAULT_OUTPUT_LIMIT_BYTES, DEFAULT_SHELL_TIMEOUT_SECS,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug)]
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
            PlannerMode::Real => self.base_url.is_some() && self.model.is_some(),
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
    Unconfigured,
}

impl FingerprintMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Embedding => "embedding",
            Self::Unconfigured => "unconfigured",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FingerprintConfig {
    pub mode: FingerprintMode,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub model: Option<String>,
    pub timeout_secs: u64,
    pub kb_path: PathBuf,
    pub min_score: f64,
    pub max_candidates: usize,
}

impl Default for FingerprintConfig {
    fn default() -> Self {
        Self {
            mode: FingerprintMode::Local,
            base_url: None,
            api_key: None,
            model: None,
            timeout_secs: 30,
            kb_path: PathBuf::from("data/knowledge.jsonl"),
            min_score: 0.28,
            max_candidates: 3,
        }
    }
}

impl FingerprintConfig {
    pub fn is_configured(&self) -> bool {
        match self.mode {
            FingerprintMode::Local => true,
            FingerprintMode::Embedding => self.base_url.is_some() && self.model.is_some(),
            FingerprintMode::Unconfigured => false,
        }
    }

    pub fn mode_label(&self) -> &'static str {
        self.mode.as_str()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchProvider {
    Searxng,
    Tavily,
    Brave,
    DuckDuckGo,
}

impl SearchProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Searxng => "searxng",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::DuckDuckGo => "duckduckgo",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "searxng" | "searx" => Some(Self::Searxng),
            "tavily" => Some(Self::Tavily),
            "brave" => Some(Self::Brave),
            "duckduckgo" | "ddg" => Some(Self::DuckDuckGo),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SearchConfig {
    pub provider: Option<SearchProvider>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub timeout_secs: u64,
    pub max_results: usize,
}

impl SearchConfig {
    pub fn is_configured(&self) -> bool {
        let Some(provider) = self.provider else {
            return false;
        };
        match provider {
            SearchProvider::Searxng => self.base_url.is_some(),
            SearchProvider::Tavily => self.api_key.is_some(),
            SearchProvider::Brave => self.api_key.is_some(),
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
            _ => None,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct DialogueConfig {
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub small_model: Option<String>,
    pub reasoning_model: Option<String>,
    pub timeout_secs: u64,
}

impl DialogueConfig {
    pub fn is_configured(&self) -> bool {
        self.base_url.is_some() && self.small_model.is_some() && self.reasoning_model.is_some()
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
    pub limits: LimitsConfig,
    pub max_workers: usize,
    pub max_upload_bytes: usize,
    pub max_files_per_upload: usize,
    pub max_tasks_per_round: usize,
    pub max_rounds_per_problem: u64,
    pub event_retention: Option<usize>,
    pub shell_timeout_secs: u64,
    pub output_limit_bytes: usize,
    pub global_private_markers: Vec<String>,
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
            limits: LimitsConfig::default(),
            max_workers: DEFAULT_MAX_WORKERS,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            max_files_per_upload: DEFAULT_MAX_FILES_PER_UPLOAD,
            max_tasks_per_round: DEFAULT_MAX_TASKS_PER_ROUND,
            max_rounds_per_problem: DEFAULT_MAX_ROUNDS_PER_PROBLEM,
            event_retention: None,
            shell_timeout_secs: DEFAULT_SHELL_TIMEOUT_SECS,
            output_limit_bytes: DEFAULT_OUTPUT_LIMIT_BYTES,
            global_private_markers: Vec::new(),
            faults: Arc::new(Faults::default()),
        }
    }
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
    raw.map(|s| {
        s.split(',')
            .map(|m| m.trim().to_string())
            .filter(|m| m.len() >= 2)
            .collect()
    })
    .unwrap_or_default()
}

impl AppConfig {
    /// Load configuration from `BATON_*` environment variables.
    ///
    /// Real workflow mode is only enabled when both base URL and model are
    /// present; there is no silent fallback to mock planning.
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Some(bind) = env_str("BATON_BIND") {
            cfg.bind = bind;
        }
        if let Some(dir) = env_str("BATON_DATA_DIR") {
            cfg.data_dir = PathBuf::from(dir);
        }
        if let Some(v) = env_usize("BATON_MAX_WORKERS") {
            cfg.max_workers = v.max(1);
        }
        if let Some(v) = env_usize("BATON_MAX_UPLOAD_BYTES") {
            cfg.max_upload_bytes = v.max(1);
        }
        if let Some(v) = env_usize("BATON_MAX_FILES") {
            cfg.max_files_per_upload = v.max(1);
        }
        if let Some(v) = env_usize("BATON_MAX_TASKS_PER_ROUND") {
            cfg.max_tasks_per_round = v.max(1);
        }
        if let Some(v) = env_u64("BATON_MAX_ROUNDS_PER_PROBLEM") {
            cfg.max_rounds_per_problem = v.max(1);
        }
        if let Some(v) = env_usize("BATON_EVENT_RETENTION") {
            cfg.event_retention = if v == 0 { None } else { Some(v) };
        }
        if let Some(v) = env_u64("BATON_SHELL_TIMEOUT_SECS") {
            cfg.shell_timeout_secs = v.max(1);
        }
        if let Some(v) = env_usize("BATON_OUTPUT_LIMIT_BYTES") {
            cfg.output_limit_bytes = v.max(1024);
        }
        cfg.global_private_markers = parse_markers(env_str("BATON_PRIVATE_MARKERS"));

        // Workflow / main model.
        let wf = &mut cfg.workflow;
        wf.base_url = env_str("BATON_WORKFLOW_BASE_URL");
        wf.api_key = env_str("BATON_WORKFLOW_API_KEY");
        wf.model = env_str("BATON_WORKFLOW_MODEL");
        wf.timeout_secs = env_u64("BATON_WORKFLOW_TIMEOUT_SECS").unwrap_or(60).max(1);
        wf.input_cost_per_1k = env_f64("BATON_WORKFLOW_INPUT_COST_PER_1K").unwrap_or(0.0);
        wf.output_cost_per_1k = env_f64("BATON_WORKFLOW_OUTPUT_COST_PER_1K").unwrap_or(0.0);
        wf.mock_cost_per_call_usd = env_f64("BATON_MOCK_CALL_COST_USD").unwrap_or(0.0);
        wf.mode = match env_str("BATON_WORKFLOW_MODE").as_deref() {
            Some("mock") => PlannerMode::Mock,
            Some("real") => {
                if wf.base_url.is_some() && wf.model.is_some() {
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
                if wf.base_url.is_some() && wf.model.is_some() {
                    PlannerMode::Real
                } else {
                    PlannerMode::Unconfigured
                }
            }
        };

        // Fingerprint.
        let fp = &mut cfg.fingerprint;
        fp.mode = match env_str("BATON_FINGERPRINT_MODE").as_deref() {
            Some("local") | None => FingerprintMode::Local,
            Some("embedding") | Some("service") => FingerprintMode::Embedding,
            Some("unconfigured") | Some("none") => FingerprintMode::Unconfigured,
            Some(_) => FingerprintMode::Local,
        };
        fp.base_url = env_str("BATON_FINGERPRINT_BASE_URL");
        fp.api_key = env_str("BATON_FINGERPRINT_API_KEY");
        fp.model = env_str("BATON_FINGERPRINT_MODEL");
        fp.timeout_secs = env_u64("BATON_FINGERPRINT_TIMEOUT_SECS")
            .unwrap_or(30)
            .max(1);
        if let Some(path) = env_str("BATON_FINGERPRINT_KB") {
            fp.kb_path = PathBuf::from(path);
        }
        fp.min_score = env_f64("BATON_FINGERPRINT_MIN_SCORE").unwrap_or(0.28);
        fp.max_candidates = env_usize("BATON_FINGERPRINT_MAX_CANDIDATES")
            .unwrap_or(3)
            .max(1);

        // Search.
        let sc = &mut cfg.search;
        sc.provider = env_str("BATON_SEARCH_PROVIDER").and_then(|p| SearchProvider::parse(&p));
        if env_str("BATON_SEARCH_PROVIDER").is_some() && sc.provider.is_none() {
            eprintln!("警告: 未知的 BATON_SEARCH_PROVIDER，搜索模块将保持未配置");
        }
        sc.base_url = env_str("BATON_SEARCH_BASE_URL");
        sc.api_key = env_str("BATON_SEARCH_API_KEY");
        sc.timeout_secs = env_u64("BATON_SEARCH_TIMEOUT_SECS").unwrap_or(15).max(1);
        sc.max_results = env_usize("BATON_SEARCH_MAX_RESULTS")
            .unwrap_or(6)
            .clamp(1, 20);

        // Dialogue.
        let dg = &mut cfg.dialogue;
        dg.base_url = env_str("BATON_DIALOGUE_BASE_URL");
        dg.api_key = env_str("BATON_DIALOGUE_API_KEY");
        dg.small_model = env_str("BATON_DIALOGUE_SMALL_MODEL");
        dg.reasoning_model = env_str("BATON_DIALOGUE_REASONING_MODEL");
        dg.timeout_secs = env_u64("BATON_DIALOGUE_TIMEOUT_SECS").unwrap_or(60).max(1);

        // Budget limits.
        cfg.limits.max_cost_usd = env_f64("BATON_MAX_COST_USD");
        cfg.limits.max_wall_seconds = env_u64("BATON_MAX_WALL_SECONDS");

        cfg
    }

    /// Explicit offline mock mode (used by `--mock` and `--demo`).
    pub fn enable_mock(&mut self) {
        self.workflow.mode = PlannerMode::Mock;
    }

    pub fn for_tests(data_dir: PathBuf) -> Self {
        let mut cfg = Self {
            data_dir,
            ..Default::default()
        };
        cfg.workflow.mode = PlannerMode::Mock;
        cfg
    }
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
        assert_eq!(SearchProvider::parse("nope"), None);
    }

    #[test]
    fn fake_markers_are_parsed() {
        let markers = parse_markers(Some(" A_MARKER, B_MARKER ".into()));
        assert_eq!(
            markers,
            vec!["A_MARKER".to_string(), "B_MARKER".to_string()]
        );
    }
}
