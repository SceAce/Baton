//! Real public search smoke test (not part of offline `cargo test`).
//!
//! Usage:
//!   BATON_SEARCH_PROVIDER=searxng \
//!   BATON_SEARCH_BASE_URL=https://searxng.world \
//!   cargo run --example search_smoke -- "CTF writeup"

use baton::config::{SearchConfig, SearchProvider};
use baton::search::SearchService;
use baton::types::{SearchRequest, SharePolicy};

#[tokio::main]
async fn main() {
    let query = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "CTF writeup".to_string());
    let provider = std::env::var("BATON_SEARCH_PROVIDER")
        .ok()
        .and_then(|p| SearchProvider::parse(&p))
        .unwrap_or(SearchProvider::Searxng);
    let config = SearchConfig {
        provider: Some(provider),
        base_url: std::env::var("BATON_SEARCH_BASE_URL").ok(),
        api_key: std::env::var("BATON_SEARCH_API_KEY").ok(),
        timeout_secs: std::env::var("BATON_SEARCH_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20),
        max_results: 5,
        ..SearchConfig::default()
    };
    let service = SearchService::new(&config);
    let outcome = service
        .search(&SearchRequest {
            query,
            share: SharePolicy::default(),
        })
        .await;
    println!(
        "{}",
        serde_json::to_string_pretty(&outcome).unwrap_or_default()
    );
    if outcome.status.is_failure() {
        std::process::exit(1);
    }
}
