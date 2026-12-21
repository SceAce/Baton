//! Unified model layer: providers, models, ordered model pools, role mapping
//! and an OpenAI-compatible transport with deterministic pool failover.
//!
//! Real mode never falls back to a mock planner: when no pool member succeeds
//! the router returns a typed error. API keys are only ever placed in the
//! `Authorization` header and are redacted from `Debug` output and errors.

// RouterError intentionally carries attempt diagnostics and usage for callers.
#![allow(clippy::result_large_err)]

pub mod openai;

use crate::config::{DialogueConfig, FingerprintConfig, WorkflowConfig};
use crate::types::{ModelAttempt, ModelUsage};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use openai::{normalize_embeddings_url, parse_embeddings};

/// Maximum response body size accepted from a model/embedding provider.
pub const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
/// Upper bound accepted for `ModelConfig::max_tokens`.
pub const MAX_MODEL_MAX_TOKENS: u64 = 1_000_000;
/// Upper bound accepted for `ModelConfig::context_length`.
pub const MAX_MODEL_CONTEXT_LENGTH: u64 = 10_000_000;
/// Default output-token reserve when a model does not configure `max_tokens`.
const DEFAULT_OUTPUT_TOKENS: u64 = 2048;
const DEFAULT_TEMPERATURE: f64 = 0.1;
/// Upper bound for automatic `max_tokens` escalation after a truncated reply.
pub const MAX_AUTO_OUTPUT_TOKENS: u64 = 65_536;
/// Upper bound for the per-attempt timeout after escalating `max_tokens`.
pub const MAX_AUTO_OUTPUT_TIMEOUT_SECS: u64 = 300;
/// Floor for the automatic `max_tokens` escalation step.
const AUTO_OUTPUT_ESCALATION_FLOOR: u64 = 16_384;
/// First automatic `max_tokens` target when the request sent no limit.
const AUTO_OUTPUT_ESCALATION_INITIAL: u64 = 32_768;
/// Maximum number of automatic escalations per pool-member attempt.
const MAX_AUTO_OUTPUT_ESCALATIONS: u32 = 2;
/// Maximum number of automatic timeout escalations per pool-member attempt
/// (for example 60s → 120s → 240s).
const MAX_AUTO_TIMEOUT_RETRIES: u32 = 2;
/// Shared cap on internal request attempts for one pool member (initial request
/// plus truncation/timeout retries), so combined retries can never loop
/// unboundedly.
const MAX_INTERNAL_REQUEST_ATTEMPTS: u32 = 4;
/// Default provider cooldown after deterministic auth/billing errors
/// (HTTP 401/402/403).
pub const DEFAULT_PROVIDER_COOLDOWN_SECS: u64 = 600;
/// Default floor for automatic timeout escalation (e.g. 1s/60s → 120s).
const AUTO_TIMEOUT_ESCALATION_FLOOR_SECS: u64 = 120;
/// User-facing remediation hint attached to truncation diagnostics.
pub const TRUNCATION_HINT: &str = "请提高 max_tokens / 降低思考强度 / 简化输入";

pub(crate) use openai::OpenAiError;
pub use openai::ResponseIssue;

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn default_temperature() -> f64 {
    DEFAULT_TEMPERATURE
}

/// Resolve an API key from a direct value and/or an environment variable name.
///
/// Blank/whitespace values are treated as unconfigured. The direct value wins
/// when non-empty; otherwise the named environment variable is read.
pub fn resolve_api_key(direct: Option<&str>, env_name: Option<&str>) -> Option<String> {
    if let Some(value) = direct.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(value.to_string());
    }
    let name = env_name.map(str::trim).filter(|name| !name.is_empty())?;
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    OpenAiCompatible,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai_compatible",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai_compatible" | "openai-compatible" => Some(Self::OpenAiCompatible),
            _ => None,
        }
    }
}

/// One upstream provider. `api_key` is secret and is redacted from `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub timeout_secs: u64,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::OpenAiCompatible,
            base_url: String::new(),
            api_key: None,
            api_key_env: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("api_key_env", &self.api_key_env)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

impl ProviderConfig {
    pub fn resolved_api_key(&self) -> Option<String> {
        resolve_api_key(self.api_key.as_deref(), self.api_key_env.as_deref())
    }

    pub fn api_key_configured(&self) -> bool {
        self.resolved_api_key().is_some()
    }

    pub fn effective_timeout_secs(&self) -> u64 {
        self.timeout_secs.max(1)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelConfig {
    pub provider: String,
    pub model: String,
    #[serde(default = "default_temperature")]
    pub temperature: f64,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    /// Optional context window size in tokens. When set, the Workflow planner
    /// uses it as a Baton-side budget to compact outbound decision context.
    #[serde(default)]
    pub context_length: Option<u64>,
    /// Optional reasoning effort: none/minimal/low/medium/high. `None` means
    /// the field is not sent to the provider.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub input_cost_per_1k: f64,
    #[serde(default)]
    pub output_cost_per_1k: f64,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for ModelConfig {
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct PoolConfig {
    pub members: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    WorkflowMain,
    Exploration,
    DialogueOrganizer,
    DialogueReasoning,
    Embedding,
}

impl Role {
    pub const ALL: [Role; 5] = [
        Role::WorkflowMain,
        Role::Exploration,
        Role::DialogueOrganizer,
        Role::DialogueReasoning,
        Role::Embedding,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkflowMain => "workflow_main",
            Self::Exploration => "exploration",
            Self::DialogueOrganizer => "dialogue_organizer",
            Self::DialogueReasoning => "dialogue_reasoning",
            Self::Embedding => "embedding",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "workflow_main" | "workflow-main" => Some(Self::WorkflowMain),
            "exploration" => Some(Self::Exploration),
            "dialogue_organizer" | "dialogue-organizer" => Some(Self::DialogueOrganizer),
            "dialogue_reasoning" | "dialogue-reasoning" => Some(Self::DialogueReasoning),
            "embedding" => Some(Self::Embedding),
            _ => None,
        }
    }
}

/// Role -> pool-or-model name mapping. `None` means the role is unconfigured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleConfig {
    #[serde(default)]
    pub workflow_main: Option<String>,
    #[serde(default)]
    pub exploration: Option<String>,
    #[serde(default)]
    pub dialogue_organizer: Option<String>,
    #[serde(default)]
    pub dialogue_reasoning: Option<String>,
    #[serde(default)]
    pub embedding: Option<String>,
}

impl RoleConfig {
    pub fn get(&self, role: Role) -> Option<&str> {
        match role {
            Role::WorkflowMain => self.workflow_main.as_deref(),
            Role::Exploration => self.exploration.as_deref(),
            Role::DialogueOrganizer => self.dialogue_organizer.as_deref(),
            Role::DialogueReasoning => self.dialogue_reasoning.as_deref(),
            Role::Embedding => self.embedding.as_deref(),
        }
        .map(str::trim)
        .filter(|value| !value.is_empty())
    }

    pub fn set(&mut self, role: Role, value: Option<String>) {
        let value = value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        match role {
            Role::WorkflowMain => self.workflow_main = value,
            Role::Exploration => self.exploration = value,
            Role::DialogueOrganizer => self.dialogue_organizer = value,
            Role::DialogueReasoning => self.dialogue_reasoning = value,
            Role::Embedding => self.embedding = value,
        }
    }

    pub fn is_any_configured(&self) -> bool {
        Role::ALL.iter().any(|role| self.get(*role).is_some())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointStyle {
    /// OpenAI-compatible rule: add `/v1` when the base has no `/v1` segment.
    OpenAiCompatible,
    /// Legacy dialogue rule: append `/chat/completions` without adding `/v1`.
    LegacyDialogue,
}

#[derive(Clone, Copy, Debug)]
pub struct ChatOptions<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u64>,
    pub endpoint_style: EndpointStyle,
    pub user_agent: Option<&'a str>,
}

impl<'a> ChatOptions<'a> {
    pub fn new(system: &'a str, user: &'a str) -> Self {
        Self {
            system,
            user,
            temperature: None,
            max_tokens: None,
            endpoint_style: EndpointStyle::OpenAiCompatible,
            user_agent: Some("Baton/0.1"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedModel {
    pub provider_name: String,
    pub provider: ProviderConfig,
    pub model_name: String,
    pub model: ModelConfig,
    pub pool: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ResolvedTarget {
    pub target: String,
    pub pool: Option<String>,
    pub members: Vec<ResolvedModel>,
}

#[derive(Clone, Debug)]
pub enum RouterErrorKind {
    Unconfigured,
    InvalidUrl,
    Timeout { timeout_secs: u64 },
    Connect,
    Transport,
    Http { status: u16 },
    InvalidResponse(ResponseIssue),
}

#[derive(Clone, Debug)]
pub struct RouterError {
    pub kind: RouterErrorKind,
    pub message: String,
    pub attempts: Vec<ModelAttempt>,
    pub usage: Option<ModelUsage>,
}

impl RouterError {
    fn new(kind: RouterErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            attempts: Vec::new(),
            usage: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatResult {
    pub content: String,
    pub usage: ModelUsage,
    pub provider: String,
    pub model: String,
    pub pool: Option<String>,
    pub role: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EmbeddingResult {
    pub vectors: Vec<Vec<f32>>,
    pub usage: ModelUsage,
    pub provider: String,
    pub model: String,
    pub pool: Option<String>,
    pub role: Option<String>,
}

/// Compute a USD cost rounded to six decimals; non-finite inputs yield `0.0`.
pub fn compute_cost(
    prompt_tokens: u64,
    completion_tokens: u64,
    input_cost_per_1k: f64,
    output_cost_per_1k: f64,
) -> f64 {
    let raw = (prompt_tokens as f64 / 1000.0) * input_cost_per_1k
        + (completion_tokens as f64 / 1000.0) * output_cost_per_1k;
    if !raw.is_finite() {
        return 0.0;
    }
    (raw * 1_000_000.0).round() / 1_000_000.0
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Next output budget after a `finish_reason=length` response.
///
/// Starts from at least `max(current * 4, 16_384)` and caps at
/// [`MAX_AUTO_OUTPUT_TOKENS`]. When the request sent no `max_tokens`, derives
/// the target from reported completion tokens (or 32_768) and still caps it.
/// Returns `None` once no larger valid budget remains.
fn next_max_tokens_after_truncation(
    current: Option<u64>,
    completion_tokens: Option<u64>,
) -> Option<u64> {
    match current {
        Some(current) => {
            let next = current
                .saturating_mul(4)
                .clamp(AUTO_OUTPUT_ESCALATION_FLOOR, MAX_AUTO_OUTPUT_TOKENS);
            (next > current).then_some(next)
        }
        None => {
            let derived = completion_tokens
                .map(|tokens| tokens.saturating_mul(4))
                .unwrap_or(AUTO_OUTPUT_ESCALATION_INITIAL)
                .clamp(AUTO_OUTPUT_ESCALATION_INITIAL, MAX_AUTO_OUTPUT_TOKENS);
            Some(derived)
        }
    }
}

/// Scale the per-attempt timeout with the escalated output budget (never
/// below the configured base timeout, never above
/// [`MAX_AUTO_OUTPUT_TIMEOUT_SECS`] unless the base itself is larger).
fn escalated_timeout_secs(
    base_timeout: u64,
    current_timeout: u64,
    current_max_tokens: Option<u64>,
    next_max_tokens: u64,
) -> u64 {
    let base = base_timeout.max(1);
    let upper = MAX_AUTO_OUTPUT_TIMEOUT_SECS.max(base);
    let scaled = match current_max_tokens.filter(|value| *value > 0) {
        Some(old_max) => {
            let numerator = u128::from(current_timeout) * u128::from(next_max_tokens);
            let denominator = u128::from(old_max);
            let rounded_up = numerator.div_ceil(denominator);
            u64::try_from(rounded_up).unwrap_or(u64::MAX)
        }
        None => current_timeout.saturating_mul(2),
    };
    scaled.clamp(base, upper)
}

fn truncation_issue(error: &OpenAiError) -> Option<ResponseIssue> {
    match error {
        OpenAiError::InvalidResponse { issue, .. }
            if matches!(issue, ResponseIssue::Truncated { .. }) =>
        {
            Some(issue.clone())
        }
        _ => None,
    }
}

/// Next per-attempt timeout after a request timeout.
///
/// Doubles the current timeout with a 120s floor and a
/// [`MAX_AUTO_OUTPUT_TIMEOUT_SECS`] ceiling. Returns `None` when the configured
/// base timeout is already at/above the ceiling or cannot be increased further.
fn next_timeout_after_timeout(base_timeout: u64, current_timeout: u64) -> Option<u64> {
    let base = base_timeout.max(1);
    if base >= MAX_AUTO_OUTPUT_TIMEOUT_SECS {
        return None;
    }
    let next = current_timeout.saturating_mul(2).clamp(
        AUTO_TIMEOUT_ESCALATION_FLOOR_SECS,
        MAX_AUTO_OUTPUT_TIMEOUT_SECS,
    );
    (next > current_timeout).then_some(next)
}

/// Diagnostics for timeout escalations that were attempted before the final
/// timeout error.
#[derive(Clone, Debug)]
struct TimeoutFailure {
    base_timeout_secs: u64,
    retries: u32,
    last_timeout_secs: u64,
}

fn describe_timeout_failure(context: &TimeoutFailure) -> String {
    format!(
        "已提升超时仍失败：原超时 {} 秒，共重试 {} 次，最后超时 {} 秒",
        context.base_timeout_secs, context.retries, context.last_timeout_secs
    )
}

/// Diagnostic context retained when a `max_tokens` escalation retry fails with
/// a different error (HTTP/timeout/etc.) so the original truncation is not
/// hidden by the final error message.
#[derive(Clone, Debug)]
struct EscalationFailure {
    previous_issue: ResponseIssue,
    from_max_tokens: Option<u64>,
    to_max_tokens: u64,
}

#[derive(Clone, Debug)]
struct ChatAttemptError {
    error: OpenAiError,
    escalation_failure: Option<EscalationFailure>,
    timeout_failure: Option<TimeoutFailure>,
}

fn describe_escalation_failure(context: &EscalationFailure) -> String {
    let from = context
        .from_max_tokens
        .map(|value| value.to_string())
        .unwrap_or_else(|| "未设置".to_string());
    let detail = context
        .previous_issue
        .truncation_diagnostic()
        .unwrap_or_default();
    format!(
        "max_tokens 从 {from} 提升到 {} 重试失败；先前响应被 max_tokens 截断（{detail}）",
        context.to_max_tokens
    )
}

fn attempt_error_message_for_openai(error: &OpenAiError) -> String {
    match error {
        OpenAiError::InvalidUrl => "base_url 无效".to_string(),
        OpenAiError::Timeout { .. } => "请求超时".to_string(),
        OpenAiError::Connect => "连接失败".to_string(),
        OpenAiError::Transport => "请求失败".to_string(),
        OpenAiError::Http(status) => format!("HTTP {status}"),
        OpenAiError::InvalidResponse { issue, .. } => match issue {
            ResponseIssue::NotJson => "响应不是合法 JSON".to_string(),
            ResponseIssue::TooLarge => "响应体过大".to_string(),
            ResponseIssue::MissingContent => "响应缺少 content".to_string(),
            ResponseIssue::EmptyContent => "响应 content 为空".to_string(),
            ResponseIssue::BadContent(detail) => format!("响应格式错误：{detail}"),
            ResponseIssue::BadPayload(detail) => detail.clone(),
            ResponseIssue::Truncated { .. } => format!(
                "模型响应被 max_tokens 截断（{}）；{}",
                issue.truncation_diagnostic().unwrap_or_default(),
                TRUNCATION_HINT
            ),
        },
    }
}

fn attempt_error_message(error: &ChatAttemptError) -> String {
    let mut out = attempt_error_message_for_openai(&error.error);
    if let Some(context) = &error.escalation_failure {
        out.push_str(&format!("（{}）", describe_escalation_failure(context)));
    }
    if let Some(context) = &error.timeout_failure {
        out.push_str(&format!("（{}）", describe_timeout_failure(context)));
    }
    out
}

fn raw_usage_to_usage(
    member: &ResolvedModel,
    role: Option<&str>,
    raw: openai::RawUsage,
    attempts: Vec<ModelAttempt>,
    latency_ms: u64,
) -> ModelUsage {
    let prompt = raw.prompt_tokens.unwrap_or(0);
    let completion = raw.completion_tokens.unwrap_or(0);
    ModelUsage {
        provider: Some(member.provider_name.clone()),
        model: Some(member.model.model.clone()),
        pool: member.pool.clone(),
        role: role.map(str::to_string),
        prompt_tokens: raw.prompt_tokens,
        completion_tokens: raw.completion_tokens,
        cost_usd: compute_cost(
            prompt,
            completion,
            member.model.input_cost_per_1k,
            member.model.output_cost_per_1k,
        ),
        calls: 1,
        latency_ms: Some(latency_ms),
        fallback_used: attempts.len() > 1,
        attempts,
    }
}

#[derive(Clone)]
struct OwnedChatRequest {
    system: String,
    user: String,
    temperature: Option<f64>,
    max_tokens: Option<u64>,
    endpoint_style: EndpointStyle,
    user_agent: Option<String>,
}

/// Execute one pool-member chat request, automatically escalating `max_tokens`
/// (and the per-attempt timeout) when the provider reports
/// `finish_reason=length`.
///
/// Escalation is temporary and never written back to configuration. The loop
/// is bounded by [`MAX_AUTO_OUTPUT_ESCALATIONS`] and by
/// [`MAX_AUTO_OUTPUT_TOKENS`]. Non-truncation errors and explicit
/// `ChatOptions.max_tokens` overrides (`allow_escalation == false`) are
/// returned unchanged.
async fn chat_member(
    client: &reqwest::Client,
    member: &ResolvedModel,
    request: &OwnedChatRequest,
    allow_escalation: bool,
) -> Result<openai::ChatHttpSuccess, ChatAttemptError> {
    let base_timeout = effective_timeout_secs(member);
    let api_key = member.provider.resolved_api_key();
    let temperature = request.temperature.unwrap_or(member.model.temperature);
    let mut max_tokens = request.max_tokens.or(member.model.max_tokens);
    let mut timeout_secs = base_timeout;
    let mut escalations: u32 = 0;
    let mut timeout_retries: u32 = 0;
    let mut internal_retries: u32 = 0;
    // Latest truncation issue and the max_tokens used for that request.
    let mut last_truncation: Option<(ResponseIssue, Option<u64>)> = None;

    loop {
        let result = openai::chat(
            client,
            openai::ChatHttpInput {
                base_url: &member.provider.base_url,
                api_key: api_key.as_deref(),
                model: member.model.model.trim(),
                system: &request.system,
                user: &request.user,
                temperature,
                max_tokens,
                reasoning_effort: member.model.reasoning_effort.as_deref(),
                timeout_secs,
                endpoint_style: request.endpoint_style,
                user_agent: request.user_agent.as_deref(),
            },
        )
        .await;
        match result {
            Ok(success) => return Ok(success),
            Err(error) => {
                let is_timeout = matches!(&error, OpenAiError::Timeout { .. });
                let Some(issue) = truncation_issue(&error) else {
                    if allow_escalation
                        && is_timeout
                        && timeout_retries < MAX_AUTO_TIMEOUT_RETRIES
                        && internal_retries < MAX_INTERNAL_REQUEST_ATTEMPTS.saturating_sub(1)
                    {
                        if let Some(next_timeout) =
                            next_timeout_after_timeout(base_timeout, timeout_secs)
                        {
                            tracing::warn!(
                                provider = %member.provider_name,
                                model = %member.model.model,
                                old_timeout_secs = timeout_secs,
                                new_timeout_secs = next_timeout,
                                retry = timeout_retries + 1,
                                "model request timed out; retrying with higher timeout"
                            );
                            timeout_secs = next_timeout;
                            timeout_retries += 1;
                            internal_retries += 1;
                            continue;
                        }
                    }
                    let escalation_failure = if escalations > 0 {
                        last_truncation
                            .take()
                            .map(|(previous_issue, from_max_tokens)| EscalationFailure {
                                previous_issue,
                                from_max_tokens,
                                to_max_tokens: max_tokens.unwrap_or(MAX_AUTO_OUTPUT_TOKENS),
                            })
                    } else {
                        None
                    };
                    let timeout_failure = if is_timeout && timeout_retries > 0 {
                        Some(TimeoutFailure {
                            base_timeout_secs: base_timeout,
                            retries: timeout_retries,
                            last_timeout_secs: timeout_secs,
                        })
                    } else {
                        None
                    };
                    return Err(ChatAttemptError {
                        error,
                        escalation_failure,
                        timeout_failure,
                    });
                };

                let (completion_tokens, reasoning_tokens, has_partial_content) = match &issue {
                    ResponseIssue::Truncated {
                        completion_tokens,
                        reasoning_tokens,
                        has_partial_content,
                        ..
                    } => (*completion_tokens, *reasoning_tokens, *has_partial_content),
                    _ => (None, None, false),
                };

                if allow_escalation
                    && escalations < MAX_AUTO_OUTPUT_ESCALATIONS
                    && internal_retries < MAX_INTERNAL_REQUEST_ATTEMPTS.saturating_sub(1)
                {
                    if let Some(next_max_tokens) =
                        next_max_tokens_after_truncation(max_tokens, completion_tokens)
                    {
                        let from_max_tokens = max_tokens;
                        let next_timeout = escalated_timeout_secs(
                            base_timeout,
                            timeout_secs,
                            from_max_tokens,
                            next_max_tokens,
                        );
                        tracing::warn!(
                            provider = %member.provider_name,
                            model = %member.model.model,
                            old_max_tokens = ?from_max_tokens,
                            new_max_tokens = next_max_tokens,
                            completion_tokens = ?completion_tokens,
                            reasoning_tokens = ?reasoning_tokens,
                            has_partial_content,
                            timeout_secs = next_timeout,
                            "model response truncated by max_tokens; retrying with higher max_tokens"
                        );
                        last_truncation = Some((issue, from_max_tokens));
                        max_tokens = Some(next_max_tokens);
                        timeout_secs = next_timeout;
                        escalations += 1;
                        internal_retries += 1;
                        continue;
                    }
                }

                return Err(ChatAttemptError {
                    error,
                    escalation_failure: None,
                    timeout_failure: None,
                });
            }
        }
    }
}

struct HedgeAttemptOutcome {
    index: usize,
    member: ResolvedModel,
    latency_ms: u64,
    result: Result<openai::ChatHttpSuccess, ChatAttemptError>,
}

async fn hedge_attempt(
    client: reqwest::Client,
    request: Arc<OwnedChatRequest>,
    index: usize,
    member: ResolvedModel,
) -> HedgeAttemptOutcome {
    let started = Instant::now();
    let allow_escalation = request.max_tokens.is_none();
    let result = chat_member(&client, &member, &request, allow_escalation).await;
    HedgeAttemptOutcome {
        index,
        latency_ms: elapsed_ms(started),
        member,
        result,
    }
}

fn collect_hedge_attempts(
    members: &[ResolvedModel],
    completed: &[Option<ModelAttempt>],
    started_at: &[Option<Instant>],
) -> Vec<ModelAttempt> {
    let mut attempts = Vec::new();
    for index in 0..members.len() {
        if let Some(attempt) = completed[index].clone() {
            attempts.push(attempt);
        } else if started_at[index].is_some() {
            let latency_ms = started_at[index].map(elapsed_ms).unwrap_or(0);
            attempts.push(ModelAttempt {
                provider: members[index].provider_name.clone(),
                model: members[index].model.model.clone(),
                status: None,
                ok: false,
                error: Some("并发对冲未胜出，已取消".to_string()),
                latency_ms,
            });
        }
    }
    attempts
}

#[derive(Clone, Copy, Debug)]
struct ProviderCooldown {
    until: Instant,
    status: u16,
}

fn cooldown_status(error: &OpenAiError) -> Option<u16> {
    match error {
        OpenAiError::Http(status) if matches!(*status, 401..=403) => Some(*status),
        _ => None,
    }
}

/// Ordered model pool router.
#[derive(Clone, Debug)]
pub struct ModelRouter {
    providers: BTreeMap<String, ProviderConfig>,
    models: BTreeMap<String, ModelConfig>,
    pools: BTreeMap<String, PoolConfig>,
    roles: RoleConfig,
    client: reqwest::Client,
    /// Staggered hedged-fallback delay in milliseconds. `0` keeps strict
    /// sequential pool failover (first member is only abandoned after it
    /// fails); >0 starts the next pool member concurrently if the previous
    /// attempts have not produced a valid response within this delay.
    hedge_delay_ms: u64,
    /// Shared provider cooldown table keyed by provider name. Clones share the
    /// same `Arc` so concurrent rounds skip a provider whose credentials or
    /// billing are known broken; rebuilding the router (config hot reload)
    /// starts with an empty table.
    cooldowns: Arc<Mutex<HashMap<String, ProviderCooldown>>>,
    provider_cooldown: Duration,
}

impl ModelRouter {
    pub fn new(
        providers: BTreeMap<String, ProviderConfig>,
        models: BTreeMap<String, ModelConfig>,
        pools: BTreeMap<String, PoolConfig>,
        roles: RoleConfig,
    ) -> Self {
        let client = reqwest::Client::builder()
            // Never forward the Authorization header (or request content) to a
            // redirect target.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            providers,
            models,
            pools,
            roles,
            client,
            hedge_delay_ms: 0,
            cooldowns: Arc::new(Mutex::new(HashMap::new())),
            provider_cooldown: Duration::from_secs(DEFAULT_PROVIDER_COOLDOWN_SECS),
        }
    }

    /// Configure staggered hedged fallback for chat pools.
    ///
    /// `0` disables hedging (strict sequential failover, preserving the
    /// historical behaviour used by callers that construct the router
    /// directly). Values above 60 seconds are clamped to 60 seconds.
    pub fn with_hedge_delay_ms(mut self, hedge_delay_ms: u64) -> Self {
        self.hedge_delay_ms = hedge_delay_ms.min(60_000);
        self
    }

    /// Effective hedge delay (0 means disabled).
    pub fn hedge_delay_ms(&self) -> u64 {
        self.hedge_delay_ms
    }

    /// Configure how long a provider is skipped after HTTP 401/402/403.
    /// `Duration::ZERO` disables cooldown marking (useful in tests).
    pub fn with_provider_cooldown(mut self, cooldown: Duration) -> Self {
        self.provider_cooldown = cooldown;
        self
    }

    /// Configured provider cooldown window.
    pub fn provider_cooldown(&self) -> Duration {
        self.provider_cooldown
    }

    fn provider_cooled_status(&self, provider_name: &str) -> Option<u16> {
        let mut guard = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        match guard.get(provider_name).copied() {
            Some(entry) if entry.until > now => Some(entry.status),
            Some(_) => {
                guard.remove(provider_name);
                None
            }
            None => None,
        }
    }

    fn mark_provider_cooldown(&self, provider_name: &str, status: u16) {
        if self.provider_cooldown.is_zero() {
            return;
        }
        let mut guard = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            provider_name.to_string(),
            ProviderCooldown {
                until: Instant::now() + self.provider_cooldown,
                status,
            },
        );
    }

    fn clear_provider_cooldown(&self, provider_name: &str) {
        let mut guard = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(provider_name);
    }

    fn cooldown_skipped_attempt(member: &ResolvedModel, status: u16) -> ModelAttempt {
        ModelAttempt {
            provider: member.provider_name.clone(),
            model: member.model.model.clone(),
            status: None,
            ok: false,
            error: Some(format!(
                "provider {} 处于冷却期（最近错误 HTTP {}），已跳过",
                member.provider_name, status
            )),
            latency_ms: 0,
        }
    }

    pub fn providers(&self) -> &BTreeMap<String, ProviderConfig> {
        &self.providers
    }

    pub fn models(&self) -> &BTreeMap<String, ModelConfig> {
        &self.models
    }

    pub fn pools(&self) -> &BTreeMap<String, PoolConfig> {
        &self.pools
    }

    pub fn roles(&self) -> &RoleConfig {
        &self.roles
    }

    /// Smallest positive `context_length` among models resolved for `role`.
    ///
    /// Returns `None` when the role is unconfigured/unresolvable or none of
    /// its members declares a context window.
    pub fn context_window_for_role(&self, role: Role) -> Option<u64> {
        let resolved = self.resolve_role(role).ok()?;
        resolved
            .members
            .iter()
            .filter_map(|member| member.model.context_length.filter(|value| *value > 0))
            .min()
    }

    /// Largest configured `max_tokens` among models resolved for `role`, or a
    /// 2048-token default when none configures an output limit. Used to
    /// reserve output headroom when computing the planner context budget.
    pub fn max_output_tokens_for_role(&self, role: Role) -> u64 {
        let Ok(resolved) = self.resolve_role(role) else {
            return DEFAULT_OUTPUT_TOKENS;
        };
        resolved
            .members
            .iter()
            .filter_map(|member| member.model.max_tokens.filter(|value| *value > 0))
            .max()
            .unwrap_or(DEFAULT_OUTPUT_TOKENS)
    }

    /// Whether `target` is (part of) the embedding role target.
    pub fn target_uses_embedding_role(&self, target: &str) -> bool {
        let Some(role_target) = self.roles.get(Role::Embedding) else {
            return false;
        };
        if role_target == target {
            return true;
        }
        if let Some(pool) = self.pools.get(role_target) {
            if pool.members.iter().any(|member| member == target) {
                return true;
            }
        }
        false
    }

    pub fn resolve_role(&self, role: Role) -> Result<ResolvedTarget, RouterError> {
        let Some(target) = self.roles.get(role) else {
            return Err(RouterError::new(
                RouterErrorKind::Unconfigured,
                format!("角色 {} 未配置", role.as_str()),
            ));
        };
        self.resolve_target(target)
    }

    pub fn resolve_target(&self, target: &str) -> Result<ResolvedTarget, RouterError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::Unconfigured,
                "模型/模型池名称为空",
            ));
        }
        if let Some(pool) = self.pools.get(target) {
            if pool.members.is_empty() {
                return Err(RouterError::new(
                    RouterErrorKind::Unconfigured,
                    format!("模型池 {target} 没有成员"),
                ));
            }
            let mut members = Vec::with_capacity(pool.members.len());
            for member in &pool.members {
                members.push(self.resolve_model(member, Some(target.to_string()))?);
            }
            return Ok(ResolvedTarget {
                target: target.to_string(),
                pool: Some(target.to_string()),
                members,
            });
        }
        let member = self.resolve_model(target, None)?;
        Ok(ResolvedTarget {
            target: target.to_string(),
            pool: None,
            members: vec![member],
        })
    }

    fn resolve_model(
        &self,
        model_name: &str,
        pool: Option<String>,
    ) -> Result<ResolvedModel, RouterError> {
        let model_name = model_name.trim();
        let model = self.models.get(model_name).ok_or_else(|| {
            RouterError::new(
                RouterErrorKind::Unconfigured,
                format!("未找到模型：{model_name}"),
            )
        })?;
        let provider_name = model.provider.trim();
        let provider = self.providers.get(provider_name).ok_or_else(|| {
            RouterError::new(
                RouterErrorKind::Unconfigured,
                format!("模型 {model_name} 引用的 provider 不存在：{provider_name}"),
            )
        })?;
        if provider.base_url.trim().is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::InvalidUrl,
                format!("provider {provider_name} 缺少 base_url"),
            ));
        }
        if model.model.trim().is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::Unconfigured,
                format!("模型 {model_name} 缺少 model 名称"),
            ));
        }
        Ok(ResolvedModel {
            provider_name: provider_name.to_string(),
            provider: provider.clone(),
            model_name: model_name.to_string(),
            model: model.clone(),
            pool,
        })
    }

    /// Probe one provider with a minimal `GET {base}/v1/models` request.
    pub async fn probe_provider(&self, provider_name: &str) -> Result<(), RouterError> {
        let provider_name = provider_name.trim();
        let Some(provider) = self.providers.get(provider_name) else {
            return Err(RouterError::new(
                RouterErrorKind::Unconfigured,
                format!("未找到 provider：{provider_name}"),
            ));
        };
        if provider.base_url.trim().is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::InvalidUrl,
                format!("provider {provider_name} 缺少 base_url"),
            ));
        }
        let timeout = provider.effective_timeout_secs();
        let api_key = provider.resolved_api_key();
        match openai::list_models(
            &self.client,
            &provider.base_url,
            api_key.as_deref(),
            timeout,
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                let (kind, _) = map_chat_error(&error);
                Err(RouterError {
                    kind,
                    message: router_error_message_for_openai(&error),
                    attempts: Vec::new(),
                    usage: None,
                })
            }
        }
    }

    /// Chat completion against the target referenced by `role`.
    pub async fn chat(
        &self,
        role: Role,
        options: &ChatOptions<'_>,
    ) -> Result<ChatResult, RouterError> {
        let resolved = self.resolve_role(role);
        self.chat_resolved(resolved, Some(role.as_str().to_string()), options)
            .await
    }

    /// Chat completion against a model or pool name (used by config tests).
    pub async fn chat_target(
        &self,
        target: &str,
        options: &ChatOptions<'_>,
    ) -> Result<ChatResult, RouterError> {
        let resolved = self.resolve_target(target);
        self.chat_resolved(resolved, None, options).await
    }

    async fn chat_resolved(
        &self,
        resolved: Result<ResolvedTarget, RouterError>,
        role: Option<String>,
        options: &ChatOptions<'_>,
    ) -> Result<ChatResult, RouterError> {
        let resolved = resolved?;
        if self.hedge_delay_ms > 0 && resolved.members.len() > 1 {
            return self.chat_resolved_hedged(&resolved, role, options).await;
        }
        self.chat_resolved_sequential(resolved, role, options).await
    }

    async fn chat_resolved_sequential(
        &self,
        resolved: ResolvedTarget,
        role: Option<String>,
        options: &ChatOptions<'_>,
    ) -> Result<ChatResult, RouterError> {
        let total_started = Instant::now();
        let mut attempts: Vec<ModelAttempt> = Vec::new();
        let mut last_error: Option<(
            RouterErrorKind,
            String,
            Option<openai::RawUsage>,
            ResolvedModel,
        )> = None;
        let request = OwnedChatRequest {
            system: options.system.to_string(),
            user: options.user.to_string(),
            temperature: options.temperature,
            max_tokens: options.max_tokens,
            endpoint_style: options.endpoint_style,
            user_agent: options.user_agent.map(str::to_string),
        };
        let allow_escalation = request.max_tokens.is_none();
        let cooled_statuses: Vec<Option<u16>> = resolved
            .members
            .iter()
            .map(|member| self.provider_cooled_status(&member.provider_name))
            .collect();
        let all_cooled =
            !resolved.members.is_empty() && cooled_statuses.iter().all(Option::is_some);

        for (index, member) in resolved.members.iter().enumerate() {
            if !all_cooled {
                if let Some(status) = cooled_statuses[index] {
                    tracing::warn!(
                        provider = %member.provider_name,
                        model = %member.model.model,
                        status,
                        "provider is cooling down; skipping chat member"
                    );
                    attempts.push(Self::cooldown_skipped_attempt(member, status));
                    continue;
                }
            }
            let started = Instant::now();
            let result = chat_member(&self.client, member, &request, allow_escalation).await;
            let attempt_latency = elapsed_ms(started);
            match result {
                Ok(success) => {
                    self.clear_provider_cooldown(&member.provider_name);
                    attempts.push(ModelAttempt {
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        status: Some(200),
                        ok: true,
                        error: None,
                        latency_ms: attempt_latency,
                    });
                    let total_latency = elapsed_ms(total_started);
                    let prompt = success.prompt_tokens;
                    let completion = success.completion_tokens;
                    let usage = ModelUsage {
                        provider: Some(member.provider_name.clone()),
                        model: Some(member.model.model.clone()),
                        pool: member.pool.clone(),
                        role: role.clone(),
                        prompt_tokens: prompt,
                        completion_tokens: completion,
                        cost_usd: compute_cost(
                            prompt.unwrap_or(0),
                            completion.unwrap_or(0),
                            member.model.input_cost_per_1k,
                            member.model.output_cost_per_1k,
                        ),
                        calls: 1,
                        latency_ms: Some(total_latency),
                        attempts: attempts.clone(),
                        fallback_used: attempts.len() > 1,
                    };
                    return Ok(ChatResult {
                        content: success.content,
                        usage,
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        pool: member.pool.clone(),
                        role,
                    });
                }
                Err(error) => {
                    let message = attempt_error_message(&error);
                    if let Some(status) = cooldown_status(&error.error) {
                        self.mark_provider_cooldown(&member.provider_name, status);
                    }
                    attempts.push(ModelAttempt {
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        status: error_status(&error.error),
                        ok: false,
                        error: Some(message.clone()),
                        latency_ms: attempt_latency,
                    });
                    tracing::warn!(
                        provider = %member.provider_name,
                        model = %member.model.model,
                        attempt = attempts.len(),
                        error = %message,
                        "model router chat attempt failed"
                    );
                    let (kind, raw_usage) = map_chat_error(&error.error);
                    last_error = Some((
                        kind,
                        router_error_message(&error),
                        raw_usage,
                        member.clone(),
                    ));
                }
            }
        }

        let (kind, message, raw_usage, member) = last_error.unwrap_or_else(|| {
            (
                RouterErrorKind::Unconfigured,
                "没有可用的模型成员".to_string(),
                None,
                ResolvedModel {
                    provider_name: String::new(),
                    provider: ProviderConfig::default(),
                    model_name: String::new(),
                    model: ModelConfig::default(),
                    pool: resolved.pool.clone(),
                },
            )
        });
        let total_latency = elapsed_ms(total_started);
        let usage = raw_usage.map(|raw| {
            raw_usage_to_usage(
                &member,
                role.as_deref(),
                raw,
                attempts.clone(),
                total_latency,
            )
        });
        Err(RouterError {
            kind,
            message,
            attempts,
            usage,
        })
    }

    /// Staggered hedged fallback across pool members.
    ///
    /// The first member starts immediately. If it has not produced a valid
    /// response within `hedge_delay_ms`, the next member starts concurrently;
    /// when any started attempt fails, the next unstarted member starts
    /// immediately. The first valid chat response wins and all still-pending
    /// attempts are aborted. This removes the worst-case sequential timeout
    /// chain (e.g. 60s + 60s + 31s) when a provider stalls or is slow, while
    /// `hedge_delay_ms = 0` preserves deterministic sequential failover.
    async fn chat_resolved_hedged(
        &self,
        resolved: &ResolvedTarget,
        role: Option<String>,
        options: &ChatOptions<'_>,
    ) -> Result<ChatResult, RouterError> {
        use tokio::task::JoinSet;
        use tokio::time::{sleep_until, Instant as TokioInstant};

        let total_started = Instant::now();
        let members = &resolved.members;
        let count = members.len();
        let delay = Duration::from_millis(self.hedge_delay_ms);
        let request = Arc::new(OwnedChatRequest {
            system: options.system.to_string(),
            user: options.user.to_string(),
            temperature: options.temperature,
            max_tokens: options.max_tokens,
            endpoint_style: options.endpoint_style,
            user_agent: options.user_agent.map(str::to_string),
        });

        let mut handles: JoinSet<HedgeAttemptOutcome> = JoinSet::new();
        let mut started_at: Vec<Option<Instant>> = vec![None; count];
        let mut completed: Vec<Option<ModelAttempt>> = vec![None; count];
        let mut last_error: Option<(
            RouterErrorKind,
            String,
            Option<openai::RawUsage>,
            ResolvedModel,
        )> = None;
        let cooled_statuses: Vec<Option<u16>> = members
            .iter()
            .map(|member| self.provider_cooled_status(&member.provider_name))
            .collect();
        let all_cooled = count > 0 && cooled_statuses.iter().all(Option::is_some);
        let mut schedule: Vec<usize> = Vec::new();
        for index in 0..count {
            if !all_cooled {
                if let Some(status) = cooled_statuses[index] {
                    tracing::warn!(
                        provider = %members[index].provider_name,
                        model = %members[index].model.model,
                        status,
                        "provider is cooling down; skipping hedged chat member"
                    );
                    completed[index] =
                        Some(Self::cooldown_skipped_attempt(&members[index], status));
                    continue;
                }
            }
            schedule.push(index);
        }
        let mut next_slot = 0usize;

        let mut next_deadline = TokioInstant::now() + delay;
        if let Some(&idx) = schedule.first() {
            started_at[idx] = Some(Instant::now());
            let member = members[idx].clone();
            let client = self.client.clone();
            let request = request.clone();
            handles.spawn(async move { hedge_attempt(client, request, idx, member).await });
            next_slot = 1;
        }
        loop {
            if handles.is_empty() && next_slot >= schedule.len() {
                break;
            }
            let can_start = next_slot < schedule.len();
            // `Some(joined)` is a join_next outcome (Some(Ok/Err) for a
            // finished attempt, Some(None) if the set became empty); `None`
            // means the hedge timer fired.
            let joined: Option<Option<Result<HedgeAttemptOutcome, tokio::task::JoinError>>> = tokio::select! {
                joined = handles.join_next(), if !handles.is_empty() => Some(joined),
                _ = sleep_until(next_deadline), if can_start => None,
            };
            match joined {
                Some(Some(Ok(outcome))) => {
                    let attempt_latency = outcome.latency_ms;
                    match outcome.result {
                        Ok(success) => {
                            self.clear_provider_cooldown(&outcome.member.provider_name);
                            completed[outcome.index] = Some(ModelAttempt {
                                provider: outcome.member.provider_name.clone(),
                                model: outcome.member.model.model.clone(),
                                status: Some(200),
                                ok: true,
                                error: None,
                                latency_ms: attempt_latency,
                            });
                            handles.abort_all();
                            let attempts = collect_hedge_attempts(members, &completed, &started_at);
                            let total_latency = elapsed_ms(total_started);
                            let prompt = success.prompt_tokens;
                            let completion = success.completion_tokens;
                            let usage = ModelUsage {
                                provider: Some(outcome.member.provider_name.clone()),
                                model: Some(outcome.member.model.model.clone()),
                                pool: outcome.member.pool.clone(),
                                role: role.clone(),
                                prompt_tokens: prompt,
                                completion_tokens: completion,
                                cost_usd: compute_cost(
                                    prompt.unwrap_or(0),
                                    completion.unwrap_or(0),
                                    outcome.member.model.input_cost_per_1k,
                                    outcome.member.model.output_cost_per_1k,
                                ),
                                calls: 1,
                                latency_ms: Some(total_latency),
                                attempts: attempts.clone(),
                                fallback_used: attempts.len() > 1,
                            };
                            return Ok(ChatResult {
                                content: success.content,
                                usage,
                                provider: outcome.member.provider_name.clone(),
                                model: outcome.member.model.model.clone(),
                                pool: outcome.member.pool.clone(),
                                role,
                            });
                        }
                        Err(error) => {
                            let message = attempt_error_message(&error);
                            if let Some(status) = cooldown_status(&error.error) {
                                self.mark_provider_cooldown(&outcome.member.provider_name, status);
                            }
                            completed[outcome.index] = Some(ModelAttempt {
                                provider: outcome.member.provider_name.clone(),
                                model: outcome.member.model.model.clone(),
                                status: error_status(&error.error),
                                ok: false,
                                error: Some(message.clone()),
                                latency_ms: attempt_latency,
                            });
                            tracing::warn!(
                                provider = %outcome.member.provider_name,
                                model = %outcome.member.model.model,
                                attempt = outcome.index + 1,
                                error = %message,
                                "model router hedged chat attempt failed"
                            );
                            let (kind, raw_usage) = map_chat_error(&error.error);
                            last_error = Some((
                                kind,
                                router_error_message(&error),
                                raw_usage,
                                outcome.member.clone(),
                            ));
                        }
                    }
                    // A failed attempt frees its slot: start the next member
                    // immediately instead of waiting for the hedge timer.
                    if next_slot < schedule.len() {
                        let idx = schedule[next_slot];
                        next_slot += 1;
                        started_at[idx] = Some(Instant::now());
                        let member = members[idx].clone();
                        let client = self.client.clone();
                        let request = request.clone();
                        handles.spawn(
                            async move { hedge_attempt(client, request, idx, member).await },
                        );
                        next_deadline = TokioInstant::now() + delay;
                    }
                }
                Some(Some(Err(error))) => {
                    tracing::warn!(error = %error, "model router hedge task join error");
                    if next_slot < schedule.len() {
                        let idx = schedule[next_slot];
                        next_slot += 1;
                        started_at[idx] = Some(Instant::now());
                        let member = members[idx].clone();
                        let client = self.client.clone();
                        let request = request.clone();
                        handles.spawn(
                            async move { hedge_attempt(client, request, idx, member).await },
                        );
                        next_deadline = TokioInstant::now() + delay;
                    }
                }
                Some(None) => {}
                None => {
                    // Hedge timer elapsed: start the next member concurrently.
                    let idx = schedule[next_slot];
                    next_slot += 1;
                    started_at[idx] = Some(Instant::now());
                    let member = members[idx].clone();
                    let client = self.client.clone();
                    let request = request.clone();
                    handles.spawn(async move { hedge_attempt(client, request, idx, member).await });
                    next_deadline = TokioInstant::now() + delay;
                }
            }
        }

        let (kind, message, raw_usage, member) = last_error.unwrap_or_else(|| {
            (
                RouterErrorKind::Unconfigured,
                "没有可用的模型成员".to_string(),
                None,
                ResolvedModel {
                    provider_name: String::new(),
                    provider: ProviderConfig::default(),
                    model_name: String::new(),
                    model: ModelConfig::default(),
                    pool: resolved.pool.clone(),
                },
            )
        });
        let total_latency = elapsed_ms(total_started);
        let attempts = collect_hedge_attempts(members, &completed, &started_at);
        let usage = raw_usage.map(|raw| {
            raw_usage_to_usage(
                &member,
                role.as_deref(),
                raw,
                attempts.clone(),
                total_latency,
            )
        });
        Err(RouterError {
            kind,
            message,
            attempts,
            usage,
        })
    }

    /// Embed one or more texts through the target referenced by `role`.
    pub async fn embeddings(
        &self,
        role: Role,
        inputs: &[String],
    ) -> Result<EmbeddingResult, RouterError> {
        let resolved = self.resolve_role(role);
        self.embeddings_resolved(resolved, Some(role.as_str().to_string()), inputs)
            .await
    }

    /// Embed one or more texts through a model or pool name.
    pub async fn embeddings_target(
        &self,
        target: &str,
        inputs: &[String],
    ) -> Result<EmbeddingResult, RouterError> {
        let resolved = self.resolve_target(target);
        self.embeddings_resolved(resolved, None, inputs).await
    }

    async fn embeddings_resolved(
        &self,
        resolved: Result<ResolvedTarget, RouterError>,
        role: Option<String>,
        inputs: &[String],
    ) -> Result<EmbeddingResult, RouterError> {
        let resolved = resolved?;
        let total_started = Instant::now();
        let mut attempts: Vec<ModelAttempt> = Vec::new();
        let mut last_error: Option<(RouterErrorKind, String, OpenAiError, ResolvedModel)> = None;

        for member in &resolved.members {
            let timeout_secs = effective_timeout_secs(member);
            let api_key = member.provider.resolved_api_key();
            let started = Instant::now();
            let result = openai::embeddings(
                &self.client,
                openai::EmbeddingsHttpInput {
                    base_url: &member.provider.base_url,
                    api_key: api_key.as_deref(),
                    model: member.model.model.trim(),
                    inputs,
                    timeout_secs,
                },
            )
            .await;
            let attempt_latency = elapsed_ms(started);
            match result {
                Ok(success) => {
                    attempts.push(ModelAttempt {
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        status: Some(200),
                        ok: true,
                        error: None,
                        latency_ms: attempt_latency,
                    });
                    let total_latency = elapsed_ms(total_started);
                    let prompt = success.usage.and_then(|usage| usage.prompt_tokens);
                    let completion = success.usage.and_then(|usage| usage.completion_tokens);
                    let usage = ModelUsage {
                        provider: Some(member.provider_name.clone()),
                        model: Some(member.model.model.clone()),
                        pool: member.pool.clone(),
                        role: role.clone(),
                        prompt_tokens: prompt,
                        completion_tokens: completion,
                        cost_usd: compute_cost(
                            prompt.unwrap_or(0),
                            completion.unwrap_or(0),
                            member.model.input_cost_per_1k,
                            member.model.output_cost_per_1k,
                        ),
                        calls: 1,
                        latency_ms: Some(total_latency),
                        attempts: attempts.clone(),
                        fallback_used: attempts.len() > 1,
                    };
                    return Ok(EmbeddingResult {
                        vectors: success.vectors,
                        usage,
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        pool: member.pool.clone(),
                        role,
                    });
                }
                Err(error) => {
                    let message = embeddings_error_message(&error, timeout_secs);
                    attempts.push(ModelAttempt {
                        provider: member.provider_name.clone(),
                        model: member.model.model.clone(),
                        status: error_status(&error),
                        ok: false,
                        error: Some(message.clone()),
                        latency_ms: attempt_latency,
                    });
                    tracing::warn!(
                        provider = %member.provider_name,
                        model = %member.model.model,
                        attempt = attempts.len(),
                        error = %message,
                        "model router embeddings attempt failed"
                    );
                    let (kind, err_message) = map_embeddings_error(&error, timeout_secs);
                    last_error = Some((kind, err_message, error, member.clone()));
                }
            }
        }

        let (kind, message, error, _member) = last_error.unwrap_or((
            RouterErrorKind::Unconfigured,
            "没有可用的嵌入模型成员".to_string(),
            OpenAiError::Transport,
            ResolvedModel {
                provider_name: String::new(),
                provider: ProviderConfig::default(),
                model_name: String::new(),
                model: ModelConfig::default(),
                pool: resolved.pool.clone(),
            },
        ));
        let _ = error;
        Err(RouterError {
            kind,
            message,
            attempts,
            usage: None,
        })
    }
}

fn effective_timeout_secs(member: &ResolvedModel) -> u64 {
    if member.model.timeout_secs > 0 {
        member.model.timeout_secs
    } else {
        member.provider.effective_timeout_secs()
    }
}

fn error_status(error: &OpenAiError) -> Option<u16> {
    match error {
        OpenAiError::Http(status) => Some(*status),
        _ => None,
    }
}

fn map_chat_error(error: &OpenAiError) -> (RouterErrorKind, Option<openai::RawUsage>) {
    match error {
        OpenAiError::InvalidUrl => (RouterErrorKind::InvalidUrl, None),
        OpenAiError::Timeout { timeout_secs } => (
            RouterErrorKind::Timeout {
                timeout_secs: *timeout_secs,
            },
            None,
        ),
        OpenAiError::Connect => (RouterErrorKind::Connect, None),
        OpenAiError::Transport => (RouterErrorKind::Transport, None),
        OpenAiError::Http(status) => (RouterErrorKind::Http { status: *status }, None),
        OpenAiError::InvalidResponse { issue, raw_usage } => {
            (RouterErrorKind::InvalidResponse(issue.clone()), *raw_usage)
        }
    }
}

fn router_error_message_for_openai(error: &OpenAiError) -> String {
    match error {
        OpenAiError::InvalidUrl => "模型服务 base_url 无效".to_string(),
        OpenAiError::Timeout { timeout_secs } => {
            format!("模型请求超时（超过 {timeout_secs} 秒）")
        }
        OpenAiError::Connect => "无法连接模型服务".to_string(),
        OpenAiError::Transport => "模型服务调用失败".to_string(),
        OpenAiError::Http(status) => format!("模型服务返回 HTTP {status}"),
        OpenAiError::InvalidResponse { issue, .. } => match issue {
            ResponseIssue::NotJson => "模型响应不是合法的 JSON".to_string(),
            ResponseIssue::TooLarge => "模型响应体过大".to_string(),
            ResponseIssue::MissingContent => "模型响应缺少 choices[0].message.content".to_string(),
            ResponseIssue::EmptyContent => "模型响应内容为空".to_string(),
            ResponseIssue::BadContent(detail) => format!("模型响应格式不符合要求：{detail}"),
            ResponseIssue::BadPayload(detail) => format!("模型响应格式不符合要求：{detail}"),
            ResponseIssue::Truncated { .. } => format!(
                "模型响应被 max_tokens 截断（{}）；{}",
                issue.truncation_diagnostic().unwrap_or_default(),
                TRUNCATION_HINT
            ),
        },
    }
}

fn router_error_message(error: &ChatAttemptError) -> String {
    let mut out = router_error_message_for_openai(&error.error);
    if let Some(context) = &error.escalation_failure {
        out.push_str(&format!("（{}）", describe_escalation_failure(context)));
    }
    if let Some(context) = &error.timeout_failure {
        out.push_str(&format!("（{}）", describe_timeout_failure(context)));
    }
    out
}

fn embeddings_error_message(error: &OpenAiError, timeout_secs: u64) -> String {
    match error {
        OpenAiError::InvalidUrl => "嵌入服务 base_url 配置无效".to_string(),
        OpenAiError::Timeout { .. } => {
            format!("嵌入服务请求超时（超过 {timeout_secs} 秒）")
        }
        OpenAiError::Connect => "无法连接嵌入服务（网络错误）".to_string(),
        OpenAiError::Transport => "嵌入服务请求失败（网络错误）".to_string(),
        OpenAiError::Http(status) => format!("嵌入服务返回错误状态 HTTP {status}"),
        OpenAiError::InvalidResponse { issue, .. } => match issue {
            ResponseIssue::NotJson => "嵌入服务响应格式错误：不是合法 JSON".to_string(),
            ResponseIssue::TooLarge => "嵌入服务响应体过大".to_string(),
            ResponseIssue::BadPayload(detail) => detail.clone(),
            other => format!("嵌入服务响应格式错误：{other:?}"),
        },
    }
}

fn map_embeddings_error(error: &OpenAiError, timeout_secs: u64) -> (RouterErrorKind, String) {
    let message = embeddings_error_message(error, timeout_secs);
    let kind = match error {
        OpenAiError::InvalidUrl => RouterErrorKind::InvalidUrl,
        OpenAiError::Timeout { timeout_secs } => RouterErrorKind::Timeout {
            timeout_secs: *timeout_secs,
        },
        OpenAiError::Connect => RouterErrorKind::Connect,
        OpenAiError::Transport => RouterErrorKind::Transport,
        OpenAiError::Http(status) => RouterErrorKind::Http { status: *status },
        OpenAiError::InvalidResponse { issue, .. } => {
            let issue = match issue {
                ResponseIssue::NotJson => ResponseIssue::BadPayload(message.clone()),
                other => other.clone(),
            };
            RouterErrorKind::InvalidResponse(issue)
        }
    };
    (kind, message)
}

// ---------------------------------------------------------------------------
// Legacy env/config -> router adapters
// ---------------------------------------------------------------------------

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// Build a single-model router from the legacy `BATON_WORKFLOW_*` config.
pub fn router_from_workflow_config(config: &WorkflowConfig) -> ModelRouter {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut pools = BTreeMap::new();
    let mut roles = RoleConfig::default();
    let timeout = config.timeout_secs.max(1);
    if let Some(base_url) = non_empty(config.base_url.as_deref()) {
        providers.insert(
            "openai-compatible".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: base_url.to_string(),
                api_key: non_empty(config.api_key.as_deref()).map(str::to_string),
                api_key_env: None,
                timeout_secs: timeout,
            },
        );
    }
    if let Some(model) = non_empty(config.model.as_deref()) {
        models.insert(
            "workflow-main".to_string(),
            ModelConfig {
                provider: "openai-compatible".to_string(),
                model: model.to_string(),
                temperature: 0.1,
                max_tokens: None,
                context_length: None,
                reasoning_effort: None,
                input_cost_per_1k: config.input_cost_per_1k,
                output_cost_per_1k: config.output_cost_per_1k,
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
    ModelRouter::new(providers, models, pools, roles)
}

/// Build a two-role router from the legacy `BATON_DIALOGUE_*` config.
pub fn router_from_dialogue_config(config: &DialogueConfig) -> ModelRouter {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    let pools = BTreeMap::new();
    let mut roles = RoleConfig::default();
    let timeout = config.timeout_secs.max(1);
    if let Some(base_url) = non_empty(config.base_url.as_deref()) {
        providers.insert(
            "openai-compatible".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: base_url.to_string(),
                api_key: non_empty(config.api_key.as_deref()).map(str::to_string),
                api_key_env: None,
                timeout_secs: timeout,
            },
        );
    }
    if let Some(model) = non_empty(config.small_model.as_deref()) {
        models.insert(
            "dialogue-organizer".to_string(),
            ModelConfig {
                provider: "openai-compatible".to_string(),
                model: model.to_string(),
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
    if let Some(model) = non_empty(config.reasoning_model.as_deref()) {
        models.insert(
            "dialogue-reasoning".to_string(),
            ModelConfig {
                provider: "openai-compatible".to_string(),
                model: model.to_string(),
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
    ModelRouter::new(providers, models, pools, roles)
}

/// Build an embedding-only router from the legacy fingerprint embedding config.
pub fn router_from_fingerprint_config(config: &FingerprintConfig) -> ModelRouter {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    let pools = BTreeMap::new();
    let mut roles = RoleConfig::default();
    let timeout = config.timeout_secs.max(1);
    if let Some(base_url) = non_empty(config.base_url.as_deref()) {
        providers.insert(
            "embedding-provider".to_string(),
            ProviderConfig {
                kind: ProviderKind::OpenAiCompatible,
                base_url: base_url.to_string(),
                api_key: non_empty(config.api_key.as_deref()).map(str::to_string),
                api_key_env: non_empty(config.api_key_env.as_deref()).map(str::to_string),
                timeout_secs: timeout,
            },
        );
    }
    if let Some(model) = non_empty(config.model.as_deref()) {
        models.insert(
            "embedding-model".to_string(),
            ModelConfig {
                provider: "embedding-provider".to_string(),
                model: model.to_string(),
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
    ModelRouter::new(providers, models, pools, roles)
}

/// Convenience wrapper: build a router from explicit catalog components.
pub fn build_router(
    providers: BTreeMap<String, ProviderConfig>,
    models: BTreeMap<String, ModelConfig>,
    pools: BTreeMap<String, PoolConfig>,
    roles: RoleConfig,
) -> Arc<ModelRouter> {
    Arc::new(ModelRouter::new(providers, models, pools, roles))
}

#[cfg(test)]
mod tests;
