//! W — Workflow planners.
//!
//! The workflow is the only business-decision entry point. Each round gets a
//! fresh, share-safe [`DecisionContext`] and produces one validated
//! [`PlanResult`]. This module provides:
//!
//! * [`MockPlanner`] — deterministic offline planner used by the M1 demo and
//!   tests. It is selected only when the mode is explicitly `mock`.
//! * [`LlmPlanner`] — real OpenAI-compatible chat-completions planner with
//!   strict `PlanOutput` validation.
//! * [`UnconfiguredPlanner`] — refuses to decide when real mode is incomplete;
//!   there is never a silent fallback to mock.
//!
//! [`planner_from_config`] is the entry point used by the engine/application.

mod llm;
mod mock;
mod validate;

pub use llm::LlmPlanner;
pub use mock::MockPlanner;

use crate::config::WorkflowConfig;
use crate::types::{DecisionContext, ModelUsage, PlanResult, PlannerMode, WaitingCode};
use async_trait::async_trait;
use std::sync::Arc;

/// Classification of a planner failure. Each kind maps to a stable error code
/// and waiting code so the engine/UI can report *why* a round failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannerErrorKind {
    Unconfigured,
    InvalidResponse,
    Timeout,
    Unavailable,
}

/// A failed decision round. No partial plan is ever returned alongside it.
#[derive(Clone, Debug)]
pub struct PlannerError {
    pub kind: PlannerErrorKind,
    pub message: String,
    /// Usage parsed from the model reply, when available, so the engine can
    /// still record calls/tokens/cost for a rejected reply.
    pub usage: Option<ModelUsage>,
}

impl PlannerError {
    pub fn unconfigured(message: impl Into<String>) -> Self {
        Self {
            kind: PlannerErrorKind::Unconfigured,
            message: message.into(),
            usage: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: PlannerErrorKind::InvalidResponse,
            message: message.into(),
            usage: None,
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: PlannerErrorKind::Timeout,
            message: message.into(),
            usage: None,
        }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            kind: PlannerErrorKind::Unavailable,
            message: message.into(),
            usage: None,
        }
    }

    /// Attach usage parsed from the model reply (used for invalid responses).
    pub fn with_usage(mut self, usage: ModelUsage) -> Self {
        self.usage = Some(usage);
        self
    }

    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self.kind {
            PlannerErrorKind::Unconfigured => "unconfigured",
            PlannerErrorKind::InvalidResponse => "model_invalid",
            PlannerErrorKind::Timeout => "model_timeout",
            PlannerErrorKind::Unavailable => "model_error",
        }
    }

    /// Waiting code the engine should surface for this failure.
    pub fn waiting_code(&self) -> WaitingCode {
        match self.kind {
            PlannerErrorKind::Unconfigured => WaitingCode::Unconfigured,
            PlannerErrorKind::InvalidResponse => WaitingCode::ModelInvalid,
            PlannerErrorKind::Timeout | PlannerErrorKind::Unavailable => WaitingCode::ModelError,
        }
    }
}

impl std::fmt::Display for PlannerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code())
    }
}

impl std::error::Error for PlannerError {}

/// Main decision-model interface. Implementations are cheap to share behind an
/// `Arc` and must be safe to call from concurrent rounds.
#[async_trait]
pub trait Planner: Send + Sync {
    fn mode(&self) -> PlannerMode;
    fn name(&self) -> &str;
    async fn decide(&self, ctx: &DecisionContext) -> Result<PlanResult, PlannerError>;
}

/// Planner used when real mode is not fully configured.
///
/// It always fails with [`PlannerErrorKind::Unconfigured`]; it never falls back
/// to mock planning.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnconfiguredPlanner;

#[async_trait]
impl Planner for UnconfiguredPlanner {
    fn mode(&self) -> PlannerMode {
        PlannerMode::Unconfigured
    }

    fn name(&self) -> &str {
        "unconfigured"
    }

    async fn decide(&self, _ctx: &DecisionContext) -> Result<PlanResult, PlannerError> {
        Err(PlannerError::unconfigured("主决策模型未配置"))
    }
}

/// Build the planner selected by the workflow configuration.
///
/// * `Mock` → [`MockPlanner`] with the configured per-call cost;
/// * `Real` with non-empty `base_url` and `model` → [`LlmPlanner`];
/// * anything else → [`UnconfiguredPlanner`] (no silent mock fallback).
pub fn planner_from_config(config: &WorkflowConfig) -> Arc<dyn Planner> {
    match config.mode {
        PlannerMode::Mock => Arc::new(MockPlanner::new(config.mock_cost_per_call_usd)),
        PlannerMode::Real => {
            let has_base = config
                .base_url
                .as_deref()
                .map(str::trim)
                .is_some_and(|base| !base.is_empty());
            let has_model = config
                .model
                .as_deref()
                .map(str::trim)
                .is_some_and(|model| !model.is_empty());
            if has_base && has_model {
                Arc::new(LlmPlanner::new(config))
            } else {
                Arc::new(UnconfiguredPlanner)
            }
        }
        PlannerMode::Unconfigured => Arc::new(UnconfiguredPlanner),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DecisionContext, FactState, PlannerMode, UsageView, WaitingCode};

    fn empty_ctx() -> DecisionContext {
        DecisionContext {
            problem_id: "p1".to_string(),
            title: "测试题目".to_string(),
            target: "请分析题目".to_string(),
            target_revision: 1,
            planning_reason: "test".to_string(),
            materials: Vec::new(),
            tasks: Vec::new(),
            new_reports: Vec::new(),
            recent_reports: Vec::new(),
            new_messages: Vec::new(),
            candidates: Vec::new(),
            state: FactState::default(),
            recent_conclusions: Vec::new(),
            retry_granted: false,
            usage: UsageView::default(),
            now: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    fn real_config(base_url: Option<&str>, model: Option<&str>) -> WorkflowConfig {
        WorkflowConfig {
            mode: PlannerMode::Real,
            base_url: base_url.map(str::to_string),
            api_key: Some("test-key".to_string()),
            model: model.map(str::to_string),
            timeout_secs: 5,
            input_cost_per_1k: 0.0,
            output_cost_per_1k: 0.0,
            mock_cost_per_call_usd: 0.0,
        }
    }

    #[test]
    fn error_kinds_map_to_stable_codes_and_waiting_codes() {
        let cases = [
            (
                PlannerError::unconfigured("no config"),
                PlannerErrorKind::Unconfigured,
                "unconfigured",
                WaitingCode::Unconfigured,
            ),
            (
                PlannerError::invalid("bad reply"),
                PlannerErrorKind::InvalidResponse,
                "model_invalid",
                WaitingCode::ModelInvalid,
            ),
            (
                PlannerError::timeout("请求超时"),
                PlannerErrorKind::Timeout,
                "model_timeout",
                WaitingCode::ModelError,
            ),
            (
                PlannerError::unavailable("HTTP 500"),
                PlannerErrorKind::Unavailable,
                "model_error",
                WaitingCode::ModelError,
            ),
        ];
        for (error, kind, code, waiting) in cases {
            assert_eq!(error.kind, kind);
            assert_eq!(error.code(), code);
            assert_eq!(error.waiting_code(), waiting);
            assert!(error.usage.is_none());
            assert!(error.to_string().contains(code));
        }

        let timeout = PlannerError::timeout("模型请求超时（超过 1 秒）");
        assert!(timeout.message.contains("超时"));
        assert_eq!(timeout.code(), "model_timeout");
        assert_eq!(timeout.waiting_code(), WaitingCode::ModelError);
    }

    #[test]
    fn with_usage_attaches_usage_to_error() {
        let usage = ModelUsage {
            provider: Some("openai-compatible".to_string()),
            model: Some("m".to_string()),
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            cost_usd: 0.5,
            calls: 1,
        };
        let error = PlannerError::invalid("缺字段").with_usage(usage);
        assert_eq!(error.kind, PlannerErrorKind::InvalidResponse);
        let attached = error.usage.expect("usage attached");
        assert_eq!(attached.prompt_tokens, Some(10));
        assert_eq!(attached.calls, 1);
    }

    #[tokio::test]
    async fn planner_from_config_selects_mock_for_mock_mode() {
        let mut cfg = WorkflowConfig {
            mode: PlannerMode::Mock,
            mock_cost_per_call_usd: 0.03,
            ..WorkflowConfig::default()
        };
        // Even with stray real settings, explicit mock mode uses the mock.
        cfg.base_url = Some("http://127.0.0.1:9".to_string());
        cfg.model = Some("model".to_string());
        let planner = planner_from_config(&cfg);
        assert_eq!(planner.mode(), PlannerMode::Mock);
        assert_eq!(planner.name(), "mock");
        let result = planner
            .decide(&empty_ctx())
            .await
            .expect("mock never fails");
        assert_eq!(result.usage.cost_usd, 0.03);
        assert_eq!(result.usage.calls, 1);
        assert_eq!(result.usage.provider.as_deref(), Some("mock"));
    }

    #[test]
    fn planner_from_config_selects_real_llm_when_complete() {
        let cfg = real_config(Some("http://127.0.0.1:9"), Some("test-model"));
        let planner = planner_from_config(&cfg);
        assert_eq!(planner.mode(), PlannerMode::Real);
        assert_eq!(planner.name(), "openai-compatible");
    }

    #[tokio::test]
    async fn planner_from_config_never_silently_mocks_in_real_mode() {
        let cases = [
            real_config(None, Some("test-model")),
            real_config(Some("http://127.0.0.1:9"), None),
            real_config(None, None),
            real_config(Some("   "), Some("test-model")),
            real_config(Some("http://127.0.0.1:9"), Some("  ")),
        ];
        for cfg in cases {
            let planner = planner_from_config(&cfg);
            assert_eq!(planner.mode(), PlannerMode::Unconfigured);
            assert_eq!(planner.name(), "unconfigured");
            let err = planner
                .decide(&empty_ctx())
                .await
                .expect_err("unconfigured");
            assert_eq!(err.kind, PlannerErrorKind::Unconfigured);
            assert_eq!(err.code(), "unconfigured");
            assert_eq!(err.waiting_code(), WaitingCode::Unconfigured);
            assert!(err.usage.is_none());
        }
    }

    #[tokio::test]
    async fn planner_from_config_unconfigured_mode_stays_unconfigured() {
        let mut cfg = real_config(Some("http://127.0.0.1:9"), Some("test-model"));
        cfg.mode = PlannerMode::Unconfigured;
        let planner = planner_from_config(&cfg);
        assert_eq!(planner.mode(), PlannerMode::Unconfigured);
        let err = planner
            .decide(&empty_ctx())
            .await
            .expect_err("unconfigured");
        assert_eq!(err.kind, PlannerErrorKind::Unconfigured);
    }

    #[test]
    fn unconfigured_planner_directly_reports_unconfigured() {
        let planner = UnconfiguredPlanner;
        assert_eq!(planner.mode(), PlannerMode::Unconfigured);
        assert_eq!(planner.name(), "unconfigured");
        let err = futures_lite_block_on(planner.decide(&empty_ctx())).expect_err("unconfigured");
        assert_eq!(err.kind, PlannerErrorKind::Unconfigured);
        assert_eq!(err.code(), "unconfigured");
        assert_eq!(err.waiting_code(), WaitingCode::Unconfigured);
    }

    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("tokio runtime")
            .block_on(future)
    }
}
