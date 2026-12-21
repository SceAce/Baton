//! Smoke-test the real Dialogue and Search services using the active TOML / env configuration.
//!
//! Usage:
//!   cargo run --example services_smoke -- [path/to/config.toml]
//!
//! No API key is printed or persisted; only redacted module outcomes are shown.

use baton::config::AppConfig;
use baton::dialogue::DialogueService;
use baton::search::SearchService;
use baton::types::{DialogueRequest, SearchRequest, SharePolicy};
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let config_path = std::env::args().nth(1).map(PathBuf::from);
    let config = match AppConfig::try_load(config_path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("load config failed: {error}");
            std::process::exit(1);
        }
    };
    println!(
        "config={} workflow={} fingerprint={} search={} dialogue={}",
        config.config_file_path().display(),
        config.workflow.mode_label(),
        config.fingerprint.mode_label(),
        config.search.mode_label(),
        if config.dialogue.is_configured() {
            "configured"
        } else {
            "unconfigured"
        }
    );

    let router = Arc::new(config.effective_router());

    let dialogue = DialogueService::with_router(
        &config.dialogue,
        router.clone(),
        config.legacy_endpoint_style,
    );
    let outcome = dialogue
        .consult(&DialogueRequest {
            problem_id: "smoke-problem".to_string(),
            question: "How should a CTF player verify whether a text file contains hidden clues?"
                .to_string(),
            context: "A small text attachment contains repeated tokens and a trailing newline."
                .to_string(),
            share: SharePolicy::default(),
        })
        .await;
    println!(
        "dialogue: {}",
        serde_json::to_string(&outcome).unwrap_or_else(|_| "{}".to_string())
    );

    let search = SearchService::new(&config.search);
    let search_outcome = search
        .search(&SearchRequest {
            query: "CTF Wiki reverse engineering basic workflow".to_string(),
            share: SharePolicy::default(),
        })
        .await;
    println!(
        "search: {}",
        serde_json::to_string(&search_outcome).unwrap_or_else(|_| "{}".to_string())
    );
}
