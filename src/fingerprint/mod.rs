//! F — Fingerprint module.
//!
//! Matches one material version against the local CTF knowledge base and returns
//! explainable candidate references. Two backends are supported:
//!
//! * `local` — deterministic keyword/phrase scoring over filename, probe
//!   metadata (`kind`) and (local-only) text content (`local-keyword`).
//! * `embedding` — OpenAI-compatible embeddings service
//!   (`embedding:<model>`). Outbound text is sanitized with
//!   [`crate::privacy::sanitize_text`] and raw attachment text is only included
//!   when the caller marked the material as shareable.
//!
//! A normal "nothing relevant" result is `NoMatch` with an empty candidate
//! list. Configuration problems, timeouts and service/format errors are
//! reported as their own statuses and never silently fall back to the local
//! matcher.

mod embedding;
mod local;

use crate::config::{FingerprintConfig, FingerprintMode};
use crate::types::{FingerprintInput, FingerprintResult, ModuleStatus, SharePolicy};
use std::time::Instant;

pub struct FingerprintService {
    config: FingerprintConfig,
    client: Option<reqwest::Client>,
}

impl FingerprintService {
    /// Build a service from configuration. The embedding HTTP client is created
    /// once (redirects disabled so shared content is never forwarded to another
    /// host); failure to create it is reported when matching, not here.
    pub fn new(config: &FingerprintConfig) -> Self {
        let client = if config.mode == FingerprintMode::Embedding {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        } else {
            None
        };
        Self {
            config: config.clone(),
            client,
        }
    }

    /// Identifier of the active backend, included in every result.
    pub fn backend_name(&self) -> String {
        match self.config.mode {
            FingerprintMode::Local => "local-keyword".to_string(),
            FingerprintMode::Embedding => match self.configured_model() {
                Some(model) => format!("embedding:{model}"),
                None => "embedding:unconfigured".to_string(),
            },
            FingerprintMode::Unconfigured => "unconfigured".to_string(),
        }
    }

    /// Whether the selected backend has everything it needs to attempt a match.
    ///
    /// Local matching needs no external configuration; a missing custom KB is
    /// reported as an `Error` result from [`Self::match_material`]. Embedding
    /// mode requires both `base_url` and `model`; an API key is optional.
    pub fn is_configured(&self) -> bool {
        match self.config.mode {
            FingerprintMode::Local => true,
            FingerprintMode::Embedding => {
                self.configured_base_url().is_some() && self.configured_model().is_some()
            }
            FingerprintMode::Unconfigured => false,
        }
    }

    fn configured_base_url(&self) -> Option<&str> {
        self.config
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    fn configured_model(&self) -> Option<&str> {
        self.config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    /// Match one material version against the knowledge base.
    ///
    /// `local_text` is only read by the local matcher. In embedding mode it is
    /// included in the outbound query only when `input.share_allowed` is true,
    /// and every outbound string is passed through
    /// [`crate::privacy::sanitize_text`] with the supplied policy.
    pub async fn match_material(
        &self,
        input: &FingerprintInput,
        policy: &SharePolicy,
    ) -> FingerprintResult {
        let started = Instant::now();
        let backend = self.backend_name();
        let mut result = match self.config.mode {
            FingerprintMode::Local => local::match_local(&self.config, input),
            FingerprintMode::Embedding => {
                if !self.is_configured() {
                    FingerprintResult::failure(
                        ModuleStatus::Unconfigured,
                        &backend,
                        "指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model",
                    )
                } else {
                    match &self.client {
                        Some(client) => {
                            embedding::match_embedding(&self.config, client, input, policy).await
                        }
                        None => FingerprintResult::failure(
                            ModuleStatus::Error,
                            &backend,
                            "无法初始化嵌入服务 HTTP 客户端",
                        ),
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
        result.duration_ms = started.elapsed().as_millis() as u64;
        result
    }
}

#[cfg(test)]
mod tests;
