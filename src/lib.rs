//! Baton V1 library: local CTF collaboration agent.
//!
//! Modules:
//! - `workflow` — W: unique decision entry, one fresh session per round
//! - `executor` — E: isolated workspace execution and snapshots
//! - `observer` — O: independent candidate observation and human decisions
//! - `probe` — P: attachment attributes, interaction info, initial fingerprints
//! - `fingerprint` — F: local model / knowledge base matching
//! - `search` — Q: public search with provenance
//! - `dialogue` — L: small model context + reasoning model advice
//! - `tools` — ToolsManager: registry, input validation, prompt catalog and availability

pub mod config;
pub mod config_api;
pub mod config_profiles;
pub mod demo;
pub mod dialogue;
pub mod embedding_service;
pub mod engine;
pub mod error;
pub mod executor;
pub mod fingerprint;
pub mod http;
pub mod llm;
pub mod observer;
pub mod privacy;
pub mod probe;
pub mod search;
pub mod snapshots;
pub mod store;
pub mod tools;
pub mod tools_api;
pub mod types;
pub mod util;
pub mod workflow;
