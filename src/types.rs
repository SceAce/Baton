//! Shared domain and API types for Baton V1.
//!
//! Everything that crosses module boundaries lives here so that the seven
//! modules can be developed and tested independently.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const API_VERSION: &str = "v1";
pub const DEFAULT_MAX_WORKERS: usize = 5;
/// `0` means unlimited upload size. Explicit non-zero values keep enforcing the
/// historical total-size limit.
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 0;
/// Files up to this size are read into memory for full probing (text stats,
/// ZIP central directory, ELF metadata, ...). Larger uploads stream to disk and
/// only record bounded header metadata plus a full streaming SHA-256.
pub const PROBE_IN_MEMORY_LIMIT_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_MAX_FILES_PER_UPLOAD: usize = 20;
pub const DEFAULT_MAX_TASKS_PER_ROUND: usize = 20;
pub const DEFAULT_MAX_ROUNDS_PER_PROBLEM: u64 = 200;
pub const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Identifiers and small helpers
// ---------------------------------------------------------------------------

pub type ProblemId = String;
pub type MaterialId = String;
pub type TaskId = String;
pub type AttemptId = String;
pub type ReportId = String;
pub type SnapshotId = String;
pub type RunId = String;
pub type CandidateId = String;

// ---------------------------------------------------------------------------
// Problem / control state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ProblemStatus {
    /// Decisions and tasks are allowed to run.
    Running,
    /// User paused decision making. In-flight tasks may finish; queued tasks wait.
    Paused,
    /// User asked to stop; queued work is cancelled and running work is signalled.
    Stopping,
    /// Nothing is running and no new work will start until an explicit restart.
    Stopped,
    /// Nothing runnable and no new input; waiting for the human (or a limit).
    WaitingUser,
    /// Human explicitly confirmed the goal was solved.
    Completed,
    /// Human ended the problem without confirming success.
    Ended,
}

impl ProblemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::WaitingUser => "waiting_user",
            Self::Completed => "completed",
            Self::Ended => "ended",
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Completed | Self::Ended)
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Paused | Self::WaitingUser)
    }

    pub fn is_stopped(self) -> bool {
        matches!(self, Self::Stopping | Self::Stopped)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Solved,
    Ended,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Solved => "solved",
            Self::Ended => "ended",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum WaitingCode {
    MissingMaterial,
    AwaitingUser,
    NeedClarification,
    ModelInvalid,
    ModelError,
    Unconfigured,
    BudgetLimit,
    TimeLimit,
    Blocked,
    NoProgress,
}

impl WaitingCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingMaterial => "missing_material",
            Self::AwaitingUser => "awaiting_user",
            Self::NeedClarification => "need_clarification",
            Self::ModelInvalid => "model_invalid",
            Self::ModelError => "model_error",
            Self::Unconfigured => "unconfigured",
            Self::BudgetLimit => "budget_limit",
            Self::TimeLimit => "time_limit",
            Self::Blocked => "blocked",
            Self::NoProgress => "no_progress",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "missing_material" => Self::MissingMaterial,
            "awaiting_user" => Self::AwaitingUser,
            "need_clarification" => Self::NeedClarification,
            "model_invalid" => Self::ModelInvalid,
            "model_error" => Self::ModelError,
            "unconfigured" => Self::Unconfigured,
            "budget_limit" => Self::BudgetLimit,
            "time_limit" => Self::TimeLimit,
            "blocked" => Self::Blocked,
            _ => Self::NoProgress,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaitingReason {
    pub code: WaitingCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl WaitingReason {
    pub fn new(code: WaitingCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(code: WaitingCode, message: impl Into<String>, details: Value) -> Self {
        Self {
            code,
            message: message.into(),
            details: Some(details),
        }
    }
}

// ---------------------------------------------------------------------------
// Materials and probing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MaterialKind {
    Text,
    Elf,
    Archive,
    Image,
    Pdf,
    Binary,
    Document,
    #[default]
    Other,
}

impl MaterialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Elf => "elf",
            Self::Archive => "archive",
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Binary => "binary",
            Self::Document => "document",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileReject {
    pub code: String,
    pub message: String,
}

impl FileReject {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextProbe {
    pub line_count: u64,
    pub char_count: u64,
    pub word_count: u64,
    pub utf8: bool,
    pub printable_ratio: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ElfProbe {
    pub class: String,
    pub endianness: String,
    pub elf_type: String,
    pub machine: String,
    pub entry: u64,
    pub stripped: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub name: String,
    pub compressed_size: Option<u64>,
    pub uncompressed_size: Option<u64>,
    pub encrypted: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArchiveProbe {
    pub format: String,
    pub entry_count: u64,
    pub entries: Vec<ArchiveEntry>,
    pub truncated: bool,
    pub encrypted: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PdfProbe {
    pub header: String,
    pub encrypted: Option<bool>,
    pub page_count: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageProbe {
    pub format: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InteractionProbe {
    pub target: String,
    #[serde(default)]
    pub provided_info: Vec<String>,
}

/// Result of probing one material version.
///
/// Fields that could not be determined are listed in `unknown_fields` and stay
/// unknown instead of being guessed.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ProbeResult {
    pub material_version_id: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    pub kind: MaterialKind,
    pub mime: String,
    pub extension: Option<String>,
    pub encoding: Option<String>,
    pub text: Option<TextProbe>,
    pub elf: Option<ElfProbe>,
    pub archive: Option<ArchiveProbe>,
    pub pdf: Option<PdfProbe>,
    pub image: Option<ImageProbe>,
    pub interaction: Option<InteractionProbe>,
    #[serde(default)]
    pub unknown_fields: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Fingerprint module
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModuleStatus {
    Ok,
    NoMatch,
    Unconfigured,
    Timeout,
    Error,
}

impl ModuleStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NoMatch => "no_match",
            Self::Unconfigured => "unconfigured",
            Self::Timeout => "timeout",
            Self::Error => "error",
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(self, Self::Unconfigured | Self::Timeout | Self::Error)
    }
}

/// Fixed identity of a returned KB candidate. Present only when the loaded
/// source is an approved release package; legacy snapshots keep `None`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct KbReferenceIdentity {
    pub catalog_id: String,
    pub kb_id: String,
    pub revision: i64,
    pub content_sha256: String,
    pub release_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FingerprintCandidate {
    pub kb_id: String,
    pub title: String,
    pub score: f64,
    pub source: String,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_version_id: Option<String>,
    #[serde(default)]
    pub matched_fields: Vec<String>,
    /// Fixed KB revision/release identity when loaded from a release package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_ref: Option<KbReferenceIdentity>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FingerprintResult {
    pub status: ModuleStatus,
    pub candidates: Vec<FingerprintCandidate>,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    /// Token/cost usage reported by the embedding or local-model backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
    /// Number of real HTTP calls actually made (0 for local matching or
    /// failures that happened before any request was sent).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub external_calls: u64,
}

impl FingerprintResult {
    pub fn failure(
        status: ModuleStatus,
        backend: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            status,
            candidates: Vec::new(),
            backend: backend.into(),
            error: Some(error.into()),
            duration_ms: 0,
            usage: None,
            external_calls: 0,
        }
    }
}

/// Input handed to the fingerprint module for one material version.
///
/// `local_text` is only available for local matching. The embedding backend
/// must not send it unless `share_allowed` is true, and must always sanitize
/// it with the supplied [`SharePolicy`].
#[derive(Clone, Debug)]
pub struct FingerprintInput {
    pub problem_id: String,
    pub material_id: String,
    pub filename: String,
    pub sha256: String,
    pub kind: MaterialKind,
    pub size: u64,
    pub probe: ProbeResult,
    pub local_text: Option<String>,
    pub share_allowed: bool,
}

// ---------------------------------------------------------------------------
// Search module
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchSource {
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub summary: String,
    #[serde(default)]
    pub sources: Vec<SearchSource>,
    /// Optional provider metadata (e.g. DeepSeek search results).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Provider relevance score (e.g. DeepSeek `rerank_score`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchOutcome {
    pub status: ModuleStatus,
    pub results: Vec<SearchResult>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    /// Usage/cost estimate for paid providers (currently DeepSeek search).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
    /// 1 only when an HTTP request was actually sent to a provider.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub external_calls: u64,
}

impl SearchOutcome {
    pub fn failure(
        status: ModuleStatus,
        provider: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            status,
            results: Vec::new(),
            provider: provider.into(),
            error: Some(error.into()),
            duration_ms: 0,
            usage: None,
            external_calls: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchRequest {
    /// Raw query. The search module must sanitize it before any outbound call.
    pub query: String,
    /// Share approval for the problem (private markers, redaction policy).
    pub share: SharePolicy,
}

// ---------------------------------------------------------------------------
// Dialogue module
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogueSuggestion {
    pub text: String,
    pub rationale: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogueStep {
    pub name: String,
    pub status: ModuleStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_chars: Option<usize>,
    /// Model usage for this stage when the call completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DialogueOutcome {
    pub status: ModuleStatus,
    pub suggestions: Vec<DialogueSuggestion>,
    pub steps: Vec<DialogueStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
}

#[derive(Clone, Debug)]
pub struct DialogueRequest {
    pub problem_id: String,
    pub question: String,
    /// Shareable raw context assembled by the caller. The dialogue module must
    /// sanitize it and must never include raw unshared attachments, candidates
    /// or secrets in prompts.
    pub context: String,
    pub share: SharePolicy,
}

// ---------------------------------------------------------------------------
// Sharing / redaction policy
// ---------------------------------------------------------------------------

/// Information that must not leave the machine unless explicitly allowed.
///
/// The policy is applied by every external-facing module (workflow LLM,
/// embedding fingerprint, search, dialogue) and by outbound decision context.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SharePolicy {
    /// Problem-specific private markers (verbatim strings that must be redacted).
    #[serde(default)]
    pub private_markers: Vec<String>,
    /// Whether the target text itself may be shared. Always true by default;
    /// secrets and candidates inside it are still redacted.
    #[serde(default = "default_true")]
    pub allow_target: bool,
}

fn default_true() -> bool {
    true
}

impl SharePolicy {
    pub fn new(private_markers: Vec<String>) -> Self {
        Self {
            private_markers,
            allow_target: true,
        }
    }
}

// ---------------------------------------------------------------------------
// Tasks and execution
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Count lines / tokens / distinct values of a text material.
    TextAnalysis,
    /// Inspect metadata, strings and structure of materials.
    Inspect,
    /// Run a shell command in the isolated attempt workspace.
    Shell,
    /// Query the public search module.
    Search,
    /// Query the fingerprint module against the local knowledge base.
    Fingerprint,
    /// Ask the dialogue module for suggestions (never directly modifies facts).
    Dialogue,
    /// Analyze material(s) with the optional Probe model (read-only reference).
    ModelProbe,
    /// Probe a user-provided remote HTTP/TCP endpoint and optionally analyze
    /// the captured response with the Probe model.
    RemoteProbe,
    /// Read bounded background evidence (report / task log / snapshot file /
    /// task ledger) by stable id without re-running tasks.
    ReadEvidence,
    /// Execute a user-defined custom tool (`shell_template`) selected by `input._tool`.
    Custom,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TextAnalysis => "text_analysis",
            Self::Inspect => "inspect",
            Self::Shell => "shell",
            Self::Search => "search",
            Self::Fingerprint => "fingerprint",
            Self::Dialogue => "dialogue",
            Self::ModelProbe => "model_probe",
            Self::RemoteProbe => "remote_probe",
            Self::ReadEvidence => "read_evidence",
            Self::Custom => "custom",
        }
    }

    /// Whether the task reads the problem's material files from its workspace.
    pub fn uses_materials(self) -> bool {
        matches!(
            self,
            Self::TextAnalysis
                | Self::Inspect
                | Self::Shell
                | Self::Fingerprint
                | Self::Dialogue
                | Self::ModelProbe
                | Self::Custom
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaterialRequirement {
    /// Filename required by the task.
    pub name: String,
    /// Optional exact content hash. When present the requirement is pinned to
    /// that material version and a later re-upload with the same filename does
    /// not satisfy it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskSpec {
    pub kind: TaskKind,
    pub title: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub requirements: Vec<MaterialRequirement>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Completed,
    Failed,
    WaitingMaterial,
    Cancelled,
    Interrupted,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::WaitingMaterial => "waiting_material",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::WaitingMaterial
                | Self::Cancelled
                | Self::Interrupted
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Queued,
    Running,
    Completed,
    Failed,
    WaitingMaterial,
    Cancelled,
    Interrupted,
    Superseded,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::WaitingMaterial => "waiting_material",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Superseded => "superseded",
        }
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_queued(self) -> bool {
        matches!(self, Self::Queued)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ReportStatus {
    Completed,
    Failed,
    WaitingMaterial,
    Cancelled,
    Interrupted,
}

impl ReportStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::WaitingMaterial => "waiting_material",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn task_status(self) -> TaskStatus {
        match self {
            Self::Completed => TaskStatus::Completed,
            Self::Failed => TaskStatus::Failed,
            Self::WaitingMaterial => TaskStatus::WaitingMaterial,
            Self::Cancelled => TaskStatus::Cancelled,
            Self::Interrupted => TaskStatus::Interrupted,
        }
    }

    pub fn attempt_status(self) -> AttemptStatus {
        match self {
            Self::Completed => AttemptStatus::Completed,
            Self::Failed => AttemptStatus::Failed,
            Self::WaitingMaterial => AttemptStatus::WaitingMaterial,
            Self::Cancelled => AttemptStatus::Cancelled,
            Self::Interrupted => AttemptStatus::Interrupted,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Blocker {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<String>,
}

impl Blocker {
    pub fn missing_material(name: &str, sha256: Option<&str>) -> Self {
        let expected_version = sha256.map(|s| s.to_string());
        let message = match sha256 {
            Some(hash) => format!(
                "缺少附件 {name}（需要内容指纹 {} 的版本）",
                short_hash(hash)
            ),
            None => format!("缺少附件 {name}"),
        };
        Self {
            code: "missing_material".to_string(),
            message,
            name: Some(name.to_string()),
            sha256: sha256.map(|s| s.to_string()),
            expected_version,
        }
    }
}

pub fn short_hash(hash: &str) -> String {
    hash.chars().take(12).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateFinding {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

// ---------------------------------------------------------------------------
// Observer candidates
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    Pending,
    Confirmed,
    Excluded,
}

impl CandidateStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Excluded => "excluded",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
    /// Workspace-relative log path, e.g. `problems/<pid>/attempts/<aid>/attempt.log`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    pub source_kind: String,
}

/// A candidate event fed to the Observer (from reports, logs, or a replay).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateEvent {
    /// Stable identifier used to make replay idempotent.
    pub event_id: String,
    pub problem_id: String,
    pub value: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub attempt_id: Option<String>,
    #[serde(default)]
    pub report_id: Option<String>,
    #[serde(default)]
    pub log_path: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub material_version_ids: Vec<String>,
    #[serde(default = "default_source_kind")]
    pub source_kind: String,
}

fn default_source_kind() -> String {
    "event".to_string()
}

// ---------------------------------------------------------------------------
// Workflow planning
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlannerMode {
    Mock,
    Real,
    Unconfigured,
}

impl PlannerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Real => "real",
            Self::Unconfigured => "unconfigured",
        }
    }
}

/// One attempt made by the model router (including failed pool members).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ModelAttempt {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub latency_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ModelUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub calls: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<ModelAttempt>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback_used: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

impl ModelUsage {
    /// Merge another usage record into this one (used to aggregate stages).
    pub fn merge_from(&mut self, other: &ModelUsage) {
        if self.provider.is_none() {
            self.provider = other.provider.clone();
        }
        if self.model.is_none() {
            self.model = other.model.clone();
        }
        if self.pool.is_none() {
            self.pool = other.pool.clone();
        }
        if self.role.is_none() {
            self.role = other.role.clone();
        }
        self.prompt_tokens = match (self.prompt_tokens, other.prompt_tokens) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (None, Some(b)) => Some(b),
            (a, None) => a,
        };
        self.completion_tokens = match (self.completion_tokens, other.completion_tokens) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (None, Some(b)) => Some(b),
            (a, None) => a,
        };
        self.cost_usd = ((self.cost_usd + other.cost_usd) * 1_000_000.0).round() / 1_000_000.0;
        self.calls = self.calls.saturating_add(other.calls);
        self.latency_ms = match (self.latency_ms, other.latency_ms) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (None, Some(b)) => Some(b),
            (a, None) => a,
        };
        self.attempts.extend(other.attempts.iter().cloned());
        self.fallback_used = self.fallback_used || other.fallback_used;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaitingHint {
    pub code: String,
    pub message: String,
}

/// One evidence reference attached to a structured knowledge item.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct KnowledgeEvidenceRef {
    /// report | task | fingerprint | material | message | candidate | conclusion | source | probe
    pub kind: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_version_id: Option<String>,
}

/// Normalized knowledge item (fact / assumption / excluded) with provenance
/// and lifecycle status. Stored in `knowledge_items` + `knowledge_evidence`.
pub fn default_knowledge_revision() -> i64 {
    1
}

pub fn default_knowledge_nature() -> String {
    "claim".to_string()
}

pub fn default_knowledge_verification() -> String {
    "unverified".to_string()
}

pub fn default_knowledge_lifecycle() -> String {
    "active".to_string()
}

fn default_project_revision() -> i64 {
    1
}

/// Current projection of a normalized knowledge item. The authoritative body
/// is the immutable row in `knowledge_revisions` referenced by `revision`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeItemView {
    pub id: String,
    pub problem_id: String,
    /// Legacy compatibility kind: fact | assumption | excluded
    pub kind: String,
    /// Legacy compatibility lifecycle: active | superseded | retracted
    pub status: String,
    pub text: String,
    pub confidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_by: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<KnowledgeEvidenceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_round: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_round: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Current revision number of this knowledge identity.
    #[serde(default = "default_knowledge_revision")]
    pub revision: i64,
    /// observation | claim | assumption | conclusion | exclusion
    #[serde(default = "default_knowledge_nature")]
    pub nature: String,
    /// unverified | verified | disputed | refuted
    #[serde(default = "default_knowledge_verification")]
    pub verification: String,
    /// active | superseded | retracted
    #[serde(default = "default_knowledge_lifecycle")]
    pub lifecycle: String,
    /// Project revision this knowledge version was recorded against.
    #[serde(default = "default_project_revision")]
    pub project_revision: i64,
    /// Explicit material scope: {"kind":"material_set","materials":[{"id","version_no","sha256"}]},
    /// {"kind":"project_only"} or {"kind":"unknown"}.
    #[serde(default)]
    pub material_scope: Value,
}

fn default_kb_relation() -> String {
    "context".to_string()
}

fn default_kb_applicability() -> String {
    "unknown".to_string()
}

fn default_kb_record_type() -> String {
    "cited".to_string()
}

/// Input for recording a fixed reference to one KB revision/release from a
/// problem. KB references are background/provenance, never `supports` evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KbReferenceInput {
    #[serde(default)]
    pub ref_id: Option<String>,
    pub catalog_id: String,
    pub kb_id: String,
    pub kb_revision: i64,
    pub content_sha256: String,
    pub release_id: String,
    #[serde(default = "default_kb_relation")]
    pub relation: String,
    #[serde(default = "default_kb_applicability")]
    pub applicability: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub fingerprint_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default = "default_kb_record_type")]
    pub record_type: String,
    #[serde(default)]
    pub display_excerpt_sha256: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub legacy_unresolved: bool,
    #[serde(default)]
    pub display_excerpt: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KbReferenceView {
    pub problem_id: String,
    pub ref_id: String,
    pub catalog_id: String,
    pub kb_id: String,
    pub kb_revision: i64,
    pub content_sha256: String,
    pub release_id: String,
    pub relation: String,
    pub applicability: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub project_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub record_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_excerpt_sha256: Option<String>,
    pub truncated: bool,
    pub legacy_unresolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_excerpt: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KbReferenceContent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// Resolution of a fixed KB reference against archived releases and current
/// policy. `status` is one of available / excerpt_only / legacy_unresolved /
/// missing / withdrawn / forbidden. A newer active release is never used to
/// substitute a missing referenced version.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KbReferenceResolution {
    pub ref_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<KbReferenceContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One immutable project definition revision.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectRevisionView {
    pub problem_id: String,
    pub revision: i64,
    pub title: String,
    pub objective: String,
    #[serde(default)]
    pub scope: Value,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub stop_conditions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_revision: Option<i64>,
    pub created_at: String,
    #[serde(default)]
    pub actor_type: String,
    #[serde(default)]
    pub actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One durable state change record, independent of prunable `events`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateChangeView {
    pub id: String,
    pub problem_id: String,
    pub change_seq: i64,
    pub change_set_id: String,
    pub at: String,
    pub actor_type: String,
    pub actor_id: String,
    pub component: String,
    pub entity_type: String,
    pub entity_id: String,
    pub change_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default)]
    pub format_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_batch: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateChangesResponse {
    pub problem_id: String,
    pub project_revision: i64,
    pub as_of_change_seq: i64,
    pub total: i64,
    pub returned: usize,
    pub truncated: bool,
    #[serde(default)]
    pub changes: Vec<StateChangeView>,
}

/// Coverage-tagged section in the five-question read view.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverageView {
    /// complete | partial | not_recorded | restricted
    pub status: String,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Single-transaction read model answering the five questions in the State V2
/// design: what to do, what was done, why, why stopped here, what is open.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemOverview {
    pub problem_id: String,
    pub project_revision: i64,
    pub as_of_change_seq: i64,
    pub what_to_do: CoverageView,
    pub what_done: CoverageView,
    pub why: CoverageView,
    pub why_stopped_here: CoverageView,
    pub open_questions: CoverageView,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectRevisionsResponse {
    pub problem_id: String,
    pub project_revision: i64,
    pub revisions: Vec<ProjectRevisionView>,
}

/// Structured knowledge input used by Plan Schema v2 `state_updates`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct KnowledgeInput {
    pub text: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    #[serde(default)]
    pub confidence: Option<String>,
    #[serde(default)]
    pub verify_by: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SupersedeInput {
    pub old: String,
    pub new: KnowledgeInput,
}

/// Optional structured state updates emitted by the planner. When present the
/// engine applies these operations to normalized knowledge items; the legacy
/// `facts` / `assumptions` / `excluded` fields remain accepted for backward
/// compatibility.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StateUpdates {
    #[serde(default)]
    pub add_facts: Vec<KnowledgeInput>,
    #[serde(default)]
    pub add_assumptions: Vec<KnowledgeInput>,
    #[serde(default)]
    pub add_excluded: Vec<KnowledgeInput>,
    #[serde(default)]
    pub retract: Vec<String>,
    #[serde(default)]
    pub supersede: Vec<SupersedeInput>,
}

/// Strict schema expected from the main decision model.
///
/// `facts`, `assumptions`, `excluded`, `tasks` and `conclusion` are required
/// fields. Missing any of them makes the reply invalid and prevents a commit.
/// `state_updates` is optional structured state (Plan Schema v2).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanOutput {
    pub facts: Vec<String>,
    pub assumptions: Vec<String>,
    pub excluded: Vec<String>,
    pub tasks: Vec<TaskSpec>,
    pub conclusion: Option<String>,
    #[serde(default)]
    pub waiting: Option<WaitingHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_updates: Option<StateUpdates>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanResult {
    pub output: PlanOutput,
    #[serde(default)]
    pub usage: ModelUsage,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FactState {
    /// Verified facts in the current project range (strict projection).
    #[serde(default)]
    pub facts: Vec<String>,
    /// Unverified statements (model claims, legacy facts proposals, or
    /// verified statements whose scope cannot yet be confirmed).
    #[serde(default)]
    pub claims: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub excluded: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionMaterial {
    pub id: MaterialId,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub kind: MaterialKind,
    pub version_no: i64,
    pub share_allowed: bool,
    pub probe: ProbeResult,
    /// Present only when the material is allowed to be shared externally.
    /// Already sanitized with the problem's share policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskContext {
    pub id: TaskId,
    pub kind: TaskKind,
    pub title: String,
    pub status: TaskStatus,
    pub input: Value,
    pub requirements: Vec<MaterialRequirement>,
    pub attempt_count: i64,
    pub current_attempt_id: Option<AttemptId>,
    pub suppressed_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_report: Option<ReportView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateContext {
    pub id: CandidateId,
    pub status: CandidateStatus,
    #[serde(default)]
    pub material_version_ids: Vec<MaterialId>,
    #[serde(default)]
    pub source_task_ids: Vec<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
}

/// One bounded fingerprint summary item handed to the planner as read-only
/// reference data. Candidate values are never included here.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionFingerprint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_id: Option<MaterialId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_version_id: Option<MaterialId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// `initial`, `task` or `report`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    pub backend: String,
    pub status: ModuleStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One side of a contradictory-report conflict, sanitized and truncated.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionConflictSide {
    pub value: String,
    pub report_id: ReportId,
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub attempt_id: AttemptId,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// Conflict summary handed to the planner. Conflicts are pending human review
/// and must never be resolved by the planner on its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionConflict {
    pub key: String,
    pub status: String,
    pub message: String,
    #[serde(default)]
    pub sides: Vec<DecisionConflictSide>,
}

/// Compact origin summary for a shared/aggregated source.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionSourceOrigin {
    pub kind: String,
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    #[serde(default)]
    pub mentions: u64,
}

/// Source/common-origin summary handed to the planner as read-only reference.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionSource {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub independent_evidence_count: usize,
    #[serde(default)]
    pub shared: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<DecisionSourceOrigin>,
}

/// The complete, share-safe input for one fresh decision session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionContext {
    pub problem_id: ProblemId,
    pub title: String,
    pub target: String,
    pub target_revision: i64,
    pub planning_reason: String,
    pub materials: Vec<DecisionMaterial>,
    pub tasks: Vec<TaskContext>,
    pub new_reports: Vec<ReportView>,
    pub recent_reports: Vec<ReportView>,
    pub new_messages: Vec<MessageView>,
    pub candidates: Vec<CandidateContext>,
    pub state: FactState,
    /// Normalized active knowledge items with evidence references (read-only
    /// reference data; never auto-confirmed facts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub knowledge: Vec<KnowledgeItemView>,
    pub recent_conclusions: Vec<ConclusionView>,
    /// Bounded fingerprint summaries (initial + recent task runs), read-only
    /// reference data that never becomes a confirmed fact automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fingerprints: Vec<DecisionFingerprint>,
    /// Bounded conflict summaries pending human confirmation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<DecisionConflict>,
    /// Bounded shared-source / common-origin summaries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<DecisionSource>,
    pub retry_granted: bool,
    pub usage: UsageView,
    pub now: String,
}

// ---------------------------------------------------------------------------
// API views
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct FactStateView {
    /// Strictly verified, current-project, scope-matched facts.
    #[serde(default)]
    pub facts: Vec<String>,
    /// Unverified or scope-pending statements kept separately from facts.
    #[serde(default)]
    pub claims: Vec<String>,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default)]
    pub excluded: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct UsageView {
    #[serde(default)]
    pub workflow_calls: u64,
    #[serde(default)]
    pub external_calls: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub cost_spent_usd: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_wall_seconds: Option<u64>,
    #[serde(default)]
    pub cost_spent_usd: f64,
    #[serde(default)]
    pub elapsed_wall_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_limit_reached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_limit_reached: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemView {
    pub id: ProblemId,
    pub title: String,
    pub target: String,
    pub target_revision: i64,
    /// Logical alias of `target_revision` (always the same value).
    #[serde(default)]
    pub project_revision: i64,
    pub status: ProblemStatus,
    pub control_version: i64,
    pub control_epoch: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<CompletionView>,
    #[serde(default)]
    pub private_markers: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompletionView {
    pub outcome: Outcome,
    pub note: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub candidate_ids: Vec<String>,
    pub finished_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaterialView {
    pub id: MaterialId,
    pub problem_id: ProblemId,
    pub version_no: i64,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub kind: MaterialKind,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub share_allowed: bool,
    pub probe: ProbeResult,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FingerprintView {
    pub id: String,
    pub problem_id: ProblemId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_id: Option<MaterialId>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<AttemptId>,
    pub status: ModuleStatus,
    pub backend: String,
    pub candidates: Vec<FingerprintCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: String,
}

/// Structured, bounded digest of one report stored in `report_digests` so
/// context/read tools do not need to re-derive it from raw report rows.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReportDigest {
    pub report_id: String,
    pub problem_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub key_findings: Vec<String>,
    #[serde(default)]
    pub unknown: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReportView {
    pub id: ReportId,
    pub problem_id: ProblemId,
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub attempt_id: AttemptId,
    pub status: ReportStatus,
    pub summary: String,
    #[serde(default)]
    pub known: Vec<String>,
    #[serde(default)]
    pub unknown: Vec<String>,
    #[serde(default)]
    pub blockers: Vec<Blocker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<SnapshotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default)]
    pub late: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_round: Option<i64>,
    #[serde(default)]
    pub candidates: Vec<CandidateFinding>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttemptView {
    pub id: AttemptId,
    pub task_id: TaskId,
    pub attempt_no: i64,
    pub status: AttemptStatus,
    pub is_current: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<SnapshotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<ReportId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_from_snapshot_id: Option<SnapshotId>,
    pub material_versions: Vec<MaterialId>,
    pub log_path: String,
    pub workspace_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskView {
    pub id: TaskId,
    pub problem_id: ProblemId,
    pub kind: TaskKind,
    pub title: String,
    pub input: Value,
    pub requirements: Vec<MaterialRequirement>,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_attempt_id: Option<AttemptId>,
    pub attempt_count: i64,
    pub suppressed_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_suppressed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_report: Option<ReportView>,
    #[serde(default)]
    pub attempts: Vec<AttemptView>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageView {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub role: String,
    pub kind: String,
    pub content: String,
    #[serde(default)]
    pub force_redo: bool,
    #[serde(default)]
    pub grant_retry: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_round: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_conclusion_id: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConclusionView {
    pub id: String,
    pub problem_id: ProblemId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_no: Option<i64>,
    pub content: String,
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_text: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecisionRunView {
    pub id: RunId,
    pub problem_id: ProblemId,
    pub round_no: i64,
    pub status: String,
    pub mode: String,
    pub target_revision: i64,
    pub input_revision: i64,
    #[serde(default)]
    pub report_ids: Vec<ReportId>,
    #[serde(default)]
    pub message_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Per-member model attempts retained for failed (and successful) runs so
    /// the UI/API can show every timeout/HTTP/hedged-cancel diagnostic instead
    /// of only the final error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<ModelAttempt>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotView {
    pub id: SnapshotId,
    pub problem_id: ProblemId,
    pub task_id: TaskId,
    pub attempt_id: AttemptId,
    pub attempt_no: i64,
    pub status: String,
    pub recoverable: bool,
    pub file_count: i64,
    pub total_bytes: i64,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    pub manifest_path: String,
    pub created_at: String,
}

/// A merged missing-material prompt. Grouping includes problem, filename and
/// expected content hash so prompts never merge across problems or versions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MissingMaterialGroup {
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    pub message: String,
    pub task_ids: Vec<TaskId>,
    pub task_titles: Vec<String>,
    pub report_ids: Vec<ReportId>,
    /// Material versions with the same filename that currently exist (but do
    /// not satisfy the requirement).
    pub current_versions: Vec<MaterialVersionRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaterialVersionRef {
    pub material_id: MaterialId,
    pub version_no: i64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ProgressView {
    #[serde(default)]
    pub tasks_total: u64,
    #[serde(default)]
    pub tasks_running: u64,
    #[serde(default)]
    pub tasks_queued: u64,
    #[serde(default)]
    pub tasks_completed: u64,
    #[serde(default)]
    pub tasks_failed: u64,
    #[serde(default)]
    pub tasks_waiting: u64,
    #[serde(default)]
    pub reports_total: u64,
    #[serde(default)]
    pub pending_candidates: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_summary: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemSummaryView {
    pub id: ProblemId,
    pub title: String,
    pub target_preview: String,
    pub status: ProblemStatus,
    pub control_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<WaitingReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    pub task_count: u64,
    pub pending_candidates: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemState {
    pub problem: ProblemView,
    pub materials: Vec<MaterialView>,
    pub fingerprints: Vec<FingerprintView>,
    pub tasks: Vec<TaskView>,
    pub reports: Vec<ReportView>,
    pub candidates: Vec<CandidateView>,
    pub conclusions: Vec<ConclusionView>,
    pub messages: Vec<MessageView>,
    pub runs: Vec<DecisionRunView>,
    pub snapshots: Vec<SnapshotView>,
    pub missing_materials: Vec<MissingMaterialGroup>,
    /// Contradictory structured report claims, retained side by side and
    /// marked pending human confirmation. Arrival order never resolves them.
    #[serde(default)]
    pub conflicts: Vec<ConflictView>,
    /// Aggregated evidence origins (fingerprint / search / dialogue / report),
    /// deduplicated by canonical URL so repeated retellings are not counted as
    /// independent evidence.
    #[serde(default)]
    pub sources: Vec<SourceReference>,
    pub state: FactStateView,
    /// Normalized knowledge items with evidence references and lifecycle status.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub knowledge: Vec<KnowledgeItemView>,
    pub usage: UsageView,
    pub budget: BudgetView,
    pub progress: ProgressView,
    pub capabilities: CapabilitiesView,
    pub last_event_seq: i64,
    pub min_event_seq: i64,
    pub server_time: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConflictSide {
    pub value: String,
    pub report_id: ReportId,
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    pub attempt_id: AttemptId,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConflictView {
    pub key: String,
    pub status: String,
    pub message: String,
    pub sides: Vec<ConflictSide>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceOrigin {
    /// fingerprint | search | dialogue | report
    pub kind: String,
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    #[serde(default)]
    pub mentions: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceReference {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub origins: Vec<SourceOrigin>,
    /// Distinct origin kinds (fingerprint/search/dialogue/report).
    #[serde(default)]
    pub kinds: Vec<String>,
    /// True when the same source was independently referenced by at least two
    /// different module kinds.
    #[serde(default)]
    pub shared: bool,
    /// Number of independent module kinds backing this source. Repeated
    /// retellings within the same kind do not increase this number.
    #[serde(default)]
    pub independent_evidence_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateView {
    pub id: CandidateId,
    pub problem_id: ProblemId,
    pub value: String,
    pub status: CandidateStatus,
    #[serde(default)]
    pub material_versions: Vec<MaterialId>,
    #[serde(default)]
    pub material_version_nos: Vec<i64>,
    pub sources: Vec<CandidateSource>,
    pub task_ids: Vec<TaskId>,
    pub report_ids: Vec<ReportId>,
    pub first_seen_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// True when a newer material version exists for a filename this candidate
    /// was derived from. Such candidates must not be read as conclusions about
    /// the newer material.
    #[serde(default)]
    pub stale_material: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventView {
    pub seq: i64,
    pub event_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventsResponse {
    pub events: Vec<EventView>,
    pub last_seq: i64,
    pub min_seq: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityModuleView {
    pub mode: String,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilitiesView {
    pub version: String,
    pub workflow: CapabilityModuleView,
    pub fingerprint: CapabilityModuleView,
    pub search: CapabilityModuleView,
    pub dialogue: CapabilityModuleView,
    pub max_workers: usize,
    pub max_upload_bytes: usize,
    pub max_files_per_upload: usize,
    pub event_retention: Option<usize>,
    pub supported_extensions: Vec<String>,
}

fn default_tool_enabled() -> bool {
    true
}

fn default_tool_source() -> String {
    "builtin".to_string()
}

/// One registered tool as exposed by `/api/tools` and the ToolsManager layer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolView {
    pub name: String,
    pub title: String,
    pub description: String,
    pub input_schema: Value,
    pub prompt_usage: String,
    pub requires_materials: bool,
    /// `local` or `external` (may call a configured external service).
    pub network: String,
    pub side_effects: Vec<String>,
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    /// Whether the tool is enabled in the current configuration.
    #[serde(default = "default_tool_enabled")]
    pub enabled: bool,
    /// `builtin`, `cli` or `mcp`.
    #[serde(default = "default_tool_source")]
    pub source: String,
    /// `local` or `remote`.
    #[serde(default = "default_tool_scope")]
    pub scope: String,
    /// Alias of `network` kept for clients that expect a network label.
    #[serde(default = "default_tool_network")]
    pub tool_network: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub args_template: Option<String>,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub use_sudo: bool,
    #[serde(default)]
    pub mcp_server: Option<String>,
    #[serde(default)]
    pub mcp_tool_name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_delete: bool,
    #[serde(default)]
    pub command_template: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

fn default_tool_scope() -> String {
    "local".to_string()
}

fn default_tool_network() -> String {
    "local".to_string()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolsSettingsView {
    #[serde(default)]
    pub disabled_builtins: Vec<String>,
    #[serde(default)]
    pub disabled_mcp_tools: Vec<String>,
    #[serde(default)]
    pub local_sudo_password_configured: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolsResponse {
    pub count: usize,
    #[serde(default)]
    pub settings: ToolsSettingsView,
    pub tools: Vec<ToolView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProblemListResponse {
    pub problems: Vec<ProblemSummaryView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthResponse {
    pub ok: bool,
    pub version: String,
    pub time: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateProblemResponse {
    pub problem_id: ProblemId,
    pub replayed: bool,
    pub state: ProblemState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    pub content: String,
    #[serde(default)]
    pub force_redo: bool,
    #[serde(default)]
    pub grant_retry: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetUpdateRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    pub target: String,
    #[serde(default)]
    pub force_redo: bool,
    /// Required precondition for changing the project definition. Clients
    /// that omit it are rejected with 428 instead of silently overwriting.
    #[serde(default)]
    pub expected_project_revision: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetAdjustment {
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_wall_seconds: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub expected_control_version: Option<i64>,
    #[serde(default)]
    pub budget_adjustment: Option<BudgetAdjustment>,
    #[serde(default)]
    pub solved: Option<bool>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub candidate_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RetryTaskRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub expected_control_version: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoreRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub expected_control_version: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeVerificationRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    /// verify | dispute | refute
    pub action: String,
    pub reason: String,
    /// Parsed fixed evidence refs supporting the verification decision.
    #[serde(default)]
    pub evidence_refs: Vec<String>,
    /// Required precondition: current knowledge head revision.
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateDecisionRequest {
    #[serde(default)]
    pub request_id: Option<String>,
    pub action: String,
    #[serde(default)]
    pub note: Option<String>,
    /// Optional optimistic concurrency check against the candidate's previous
    /// decision status. Stale pages are rejected with 409.
    #[serde(default)]
    pub expected_status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimpleResponse {
    pub ok: bool,
    pub state: ProblemState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotDetailResponse {
    pub snapshot: SnapshotView,
    pub files: Vec<SnapshotFileView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotFileView {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub snapshot_id: SnapshotId,
    pub problem_id: ProblemId,
    pub task_id: TaskId,
    pub attempt_id: AttemptId,
    pub attempt_no: i64,
    pub material_versions: Vec<MaterialId>,
    pub files: Vec<SnapshotFileView>,
    pub created_at: String,
    pub format_version: u32,
}

// ---------------------------------------------------------------------------
// Misc tests / serialization helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_output_requires_core_fields() {
        let missing = serde_json::json!({"facts": [], "tasks": [], "conclusion": null});
        assert!(serde_json::from_value::<PlanOutput>(missing).is_err());
        let ok = serde_json::json!({
            "facts": ["a"],
            "assumptions": [],
            "excluded": [],
            "tasks": [],
            "conclusion": "done",
            "waiting": {"code": "awaiting_user", "message": "wait"}
        });
        let parsed: PlanOutput = serde_json::from_value(ok).unwrap();
        assert_eq!(parsed.facts, vec!["a"]);
        assert_eq!(parsed.waiting.unwrap().code, "awaiting_user");
    }

    #[test]
    fn task_spec_rejects_unknown_kind() {
        let bad = serde_json::json!({"kind": "rm_rf", "title": "bad"});
        assert!(serde_json::from_value::<TaskSpec>(bad).is_err());
    }
}
