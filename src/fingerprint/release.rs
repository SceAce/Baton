//! Knowledge-base release package resolution, validation and load diagnostics.
//!
//! A runtime KB source is one of:
//! - `legacy_file`: a plain JSONL file (backward compatible);
//! - `legacy_embedded`: the compiled-in 16-entry fallback;
//! - `release`: an immutable release directory/manifest with manifest and
//!   content hashes, optional `CURRENT` pointer and independent policy file.
//!
//! Old JSONL files are deterministic local data. Loading them does not imply
//! permission to send their content to external embedding endpoints.

use crate::config::FingerprintConfig;
use crate::util::{canonical_json, now_rfc3339, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

pub const KB_STATE_NOT_LOADED: &str = "not_loaded";
pub const KB_STATE_LEGACY_FILE: &str = "legacy_file";
pub const KB_STATE_LEGACY_EMBEDDED: &str = "legacy_embedded";
pub const KB_STATE_RELEASE: &str = "release";
pub const KB_STATE_ERROR: &str = "error";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KbLoadStatus {
    /// not_loaded | legacy_file | legacy_embedded | release | error
    pub state: String,
    pub configured_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    #[serde(default)]
    pub entries: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_sha256: Option<String>,
    #[serde(default)]
    pub external_share_allowed: bool,
    #[serde(default)]
    pub revoked_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_at: Option<String>,
    #[serde(default)]
    pub expected: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KbReleaseFile {
    pub path: String,
    pub sha256: String,
    #[serde(default)]
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KbReleaseManifest {
    pub release_id: String,
    pub catalog_id: String,
    pub kb_file: String,
    pub kb_sha256: String,
    pub entries_count: usize,
    pub policy_version: String,
    pub created_at: String,
    #[serde(default)]
    pub external_share_allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_release_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    #[serde(default)]
    pub files: Vec<KbReleaseFile>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct KbPolicy {
    #[serde(default)]
    policy_version: Option<String>,
    #[serde(default)]
    revoked_ids: Vec<String>,
    #[serde(default)]
    external_share_allowed: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
struct CurrentPointer {
    release_id: String,
    manifest_sha256: String,
}

pub(super) struct SourceMeta {
    pub revoked_ids: BTreeSet<String>,
    pub expected_entries: Option<usize>,
}

fn expected_value(config: &FingerprintConfig) -> Value {
    json!({
        "kb_path": config.kb_path.display().to_string(),
        "kb_share_allowed": config.kb_share_allowed,
    })
}

pub fn not_loaded(config: &FingerprintConfig) -> KbLoadStatus {
    KbLoadStatus {
        state: KB_STATE_NOT_LOADED.to_string(),
        configured_path: config.kb_path.display().to_string(),
        actual_path: None,
        catalog_id: None,
        release_id: None,
        policy_version: None,
        entries: None,
        kb_sha256: None,
        external_share_allowed: false,
        revoked_count: 0,
        error: None,
        loaded_at: None,
        expected: expected_value(config),
    }
}

fn failed_status(
    config: &FingerprintConfig,
    configured_path: String,
    error: String,
) -> KbLoadStatus {
    KbLoadStatus {
        state: KB_STATE_ERROR.to_string(),
        configured_path,
        actual_path: None,
        catalog_id: None,
        release_id: None,
        policy_version: None,
        entries: None,
        kb_sha256: None,
        external_share_allowed: false,
        revoked_count: 0,
        error: Some(error),
        loaded_at: None,
        expected: expected_value(config),
    }
}

fn normalize_relative(path: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(format!("发布包路径必须为相对路径：{}", path.display())),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("发布包路径不能为空".to_string());
    }
    Ok(out)
}

fn manifest_canonical_hash(manifest: &KbReleaseManifest) -> Result<String, String> {
    let mut value = serde_json::to_value(manifest).map_err(|e| e.to_string())?;
    if let Some(object) = value.as_object_mut() {
        object.remove("manifest_sha256");
    }
    Ok(sha256_hex(canonical_json(&value).as_bytes()))
}

fn release_manifest_path(path: &Path) -> Result<Option<PathBuf>, String> {
    if path.is_dir() {
        let current = path.join("CURRENT");
        if current.is_file() {
            let raw =
                std::fs::read_to_string(&current).map_err(|e| format!("无法读取 CURRENT：{e}"))?;
            let pointer: CurrentPointer = serde_json::from_str(&raw).map_err(|_| {
                "CURRENT 必须是包含 release_id 与 manifest_sha256 的 JSON".to_string()
            })?;
            if pointer.release_id.trim().is_empty()
                || pointer.release_id.contains('/')
                || pointer.release_id.contains('\\')
            {
                return Err("CURRENT.release_id 非法".to_string());
            }
            let direct = path.join(&pointer.release_id).join("manifest.json");
            let nested = path
                .join("releases")
                .join(&pointer.release_id)
                .join("manifest.json");
            let candidate = if direct.is_file() { direct } else { nested };
            let manifest = read_manifest(&candidate)?;
            let hash = manifest_canonical_hash(&manifest)?;
            if let Some(stored) = manifest.manifest_sha256.as_deref() {
                if stored != hash {
                    return Err("manifest_sha256 与清单正文不一致".to_string());
                }
            }
            if hash != pointer.manifest_sha256 {
                return Err("CURRENT.manifest_sha256 与清单不一致".to_string());
            }
            Ok(Some(candidate))
        } else if path.join("manifest.json").is_file() {
            Ok(Some(path.join("manifest.json")))
        } else {
            Ok(None)
        }
    } else if path.is_file() {
        let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
        if name == "manifest.json" || path.extension().and_then(|v| v.to_str()) == Some("json") {
            // Only treat .json as a release manifest when it parses as one;
            // malformed manifests must not silently fall back to a JSONL read.
            let _ = read_manifest(path)?;
            Ok(Some(path.to_path_buf()))
        } else {
            Ok(None)
        }
    } else {
        Ok(None)
    }
}

fn read_manifest(path: &Path) -> Result<KbReleaseManifest, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("无法读取发布清单 {}：{e}", path.display()))?;
    let manifest: KbReleaseManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("发布清单 {} 格式非法：{e}", path.display()))?;
    if manifest.release_id.trim().is_empty()
        || manifest.catalog_id.trim().is_empty()
        || manifest.kb_file.trim().is_empty()
        || manifest.kb_sha256.trim().is_empty()
        || manifest.policy_version.trim().is_empty()
    {
        return Err(
            "发布清单缺少必要字段（release_id/catalog_id/kb_file/kb_sha256/policy_version）"
                .to_string(),
        );
    }
    if let Some(stored) = manifest.manifest_sha256.as_deref() {
        let computed = manifest_canonical_hash(&manifest)?;
        if stored != computed {
            return Err("发布清单 manifest_sha256 自校验失败".to_string());
        }
    }
    Ok(manifest)
}

fn find_policy(manifest_dir: &Path, manifest: &KbReleaseManifest) -> KbPolicy {
    let mut candidates = vec![manifest_dir.join("policy.json")];
    if let Some(parent) = manifest_dir.parent() {
        candidates.push(parent.join("policy.json"));
        if let Some(grandparent) = parent.parent() {
            candidates.push(grandparent.join("policy.json"));
        }
    }
    for candidate in candidates {
        if candidate.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&candidate) {
                if let Ok(policy) = serde_json::from_str::<KbPolicy>(&raw) {
                    return policy;
                }
            }
        }
    }
    KbPolicy {
        policy_version: Some(manifest.policy_version.clone()),
        revoked_ids: Vec::new(),
        external_share_allowed: None,
    }
}

struct Resolved {
    status: KbLoadStatus,
    revoked_ids: BTreeSet<String>,
    expected_entries: Option<usize>,
    text: Option<String>,
    embedded: bool,
}

#[allow(clippy::result_large_err)]
fn resolve_source(config: &FingerprintConfig) -> Result<Resolved, KbLoadStatus> {
    let configured_path = config.kb_path.display().to_string();
    if let Some(manifest_path) = release_manifest_path(&config.kb_path)
        .map_err(|e| failed_status(config, configured_path.clone(), e))?
    {
        let manifest = read_manifest(&manifest_path)
            .map_err(|e| failed_status(config, configured_path.clone(), e))?;
        let manifest_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
        let relative_kb = normalize_relative(Path::new(&manifest.kb_file))
            .map_err(|e| failed_status(config, configured_path.clone(), e))?;
        let kb_path = manifest_dir.join(&relative_kb);
        let bytes = std::fs::read(&kb_path).map_err(|e| {
            failed_status(
                config,
                configured_path.clone(),
                format!("无法读取发布知识库 {}：{e}", kb_path.display()),
            )
        })?;
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != manifest.kb_sha256 {
            return Err(failed_status(
                config,
                configured_path,
                format!(
                    "发布知识库哈希不一致：清单 {}，实际 {}",
                    manifest.kb_sha256, actual_sha
                ),
            ));
        }
        for file in &manifest.files {
            let rel = normalize_relative(Path::new(&file.path))
                .map_err(|e| failed_status(config, configured_path.clone(), e))?;
            let path = manifest_dir.join(rel);
            let file_bytes = std::fs::read(&path).map_err(|e| {
                failed_status(
                    config,
                    configured_path.clone(),
                    format!("发布包成员缺失 {}：{e}", path.display()),
                )
            })?;
            if sha256_hex(&file_bytes) != file.sha256 {
                return Err(failed_status(
                    config,
                    configured_path,
                    format!("发布包成员哈希不一致：{}", file.path),
                ));
            }
        }
        let policy = find_policy(manifest_dir, &manifest);
        let revoked_ids: BTreeSet<String> = policy.revoked_ids.into_iter().collect();
        let policy_version = policy
            .policy_version
            .clone()
            .unwrap_or_else(|| manifest.policy_version.clone());
        let external_share_allowed = config.kb_share_allowed
            && manifest.external_share_allowed
            && policy.external_share_allowed.unwrap_or(true);
        let text = String::from_utf8(bytes).map_err(|_| {
            failed_status(
                config,
                configured_path.clone(),
                "发布知识库不是有效的 UTF-8 文本".to_string(),
            )
        })?;
        let status = KbLoadStatus {
            state: KB_STATE_RELEASE.to_string(),
            configured_path,
            actual_path: Some(kb_path.display().to_string()),
            catalog_id: Some(manifest.catalog_id.clone()),
            release_id: Some(manifest.release_id.clone()),
            policy_version: Some(policy_version),
            entries: None,
            kb_sha256: Some(manifest.kb_sha256.clone()),
            external_share_allowed,
            revoked_count: revoked_ids.len(),
            error: None,
            loaded_at: None,
            expected: expected_value(config),
        };
        return Ok(Resolved {
            status,
            revoked_ids,
            expected_entries: Some(manifest.entries_count),
            text: Some(text),
            embedded: false,
        });
    }

    match std::fs::read(&config.kb_path) {
        Ok(bytes) => {
            let sha = sha256_hex(&bytes);
            let text = String::from_utf8(bytes).map_err(|_| {
                failed_status(
                    config,
                    configured_path.clone(),
                    format!(
                        "知识库文件不是有效的 UTF-8 文本：{}",
                        config.kb_path.display()
                    ),
                )
            })?;
            let status = KbLoadStatus {
                state: KB_STATE_LEGACY_FILE.to_string(),
                configured_path,
                actual_path: Some(config.kb_path.display().to_string()),
                catalog_id: None,
                release_id: None,
                policy_version: None,
                entries: None,
                kb_sha256: Some(sha),
                external_share_allowed: config.kb_share_allowed,
                revoked_count: 0,
                error: None,
                loaded_at: None,
                expected: expected_value(config),
            };
            Ok(Resolved {
                status,
                revoked_ids: BTreeSet::new(),
                expected_entries: None,
                text: Some(text),
                embedded: false,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if super::local::allows_embedded_fallback(&config.kb_path) {
                let status = KbLoadStatus {
                    state: KB_STATE_LEGACY_EMBEDDED.to_string(),
                    configured_path,
                    actual_path: Some("<embedded:data/knowledge.jsonl>".to_string()),
                    catalog_id: None,
                    release_id: None,
                    policy_version: None,
                    entries: None,
                    kb_sha256: None,
                    external_share_allowed: config.kb_share_allowed,
                    revoked_count: 0,
                    error: None,
                    loaded_at: None,
                    expected: expected_value(config),
                };
                Ok(Resolved {
                    status,
                    revoked_ids: BTreeSet::new(),
                    expected_entries: None,
                    text: None,
                    embedded: true,
                })
            } else {
                Err(failed_status(
                    config,
                    configured_path,
                    format!("知识库文件不存在：{}", config.kb_path.display()),
                ))
            }
        }
        Err(error) => Err(failed_status(
            config,
            configured_path,
            format!("无法读取知识库文件 {}：{error}", config.kb_path.display()),
        )),
    }
}

/// Read the KB text plus source metadata for the configured fingerprint source.
pub(super) fn read_kb_text(config: &FingerprintConfig) -> Result<(String, SourceMeta), String> {
    let resolved = resolve_source(config).map_err(|status| {
        status
            .error
            .unwrap_or_else(|| "知识库来源解析失败".to_string())
    })?;
    let text = if resolved.embedded {
        super::local::EMBEDDED_KB.to_string()
    } else {
        resolved.text.unwrap_or_default()
    };
    Ok((
        text,
        SourceMeta {
            revoked_ids: resolved.revoked_ids,
            expected_entries: resolved.expected_entries,
        },
    ))
}

/// Status after building load metadata for the current config.
pub(super) fn loaded_status(
    config: &FingerprintConfig,
    entries: usize,
    error: Option<&str>,
) -> KbLoadStatus {
    match resolve_source(config) {
        Ok(resolved) => {
            let mut status = resolved.status;
            if let Some(error) = error {
                // Failed loads must not masquerade as an empty successful KB.
                status.state = KB_STATE_ERROR.to_string();
                status.entries = None;
                status.error = Some(error.to_string());
            } else {
                status.entries = Some(entries);
            }
            status.loaded_at = Some(now_rfc3339());
            status
        }
        Err(mut status) => {
            status.entries = None;
            if status.error.is_none() {
                status.error = error.map(str::to_string);
            }
            status.loaded_at = Some(now_rfc3339());
            status
        }
    }
}

/// Expected KB file hash for precomputed index consistency checks.
pub(super) fn kb_sha256_for_index_check(
    config: &FingerprintConfig,
) -> Result<Option<String>, String> {
    match resolve_source(config) {
        Ok(resolved) => Ok(resolved.status.kb_sha256),
        Err(status) => Err(status.error.unwrap_or_else(|| "知识库来源无效".to_string())),
    }
}

/// Whether the configured KB may be sent to an external embedding endpoint.
pub(super) fn outbound_allowed(config: &FingerprintConfig) -> Result<bool, String> {
    match resolve_source(config) {
        Ok(resolved) => Ok(resolved.status.external_share_allowed),
        Err(status) => Err(status.error.unwrap_or_else(|| "知识库来源无效".to_string())),
    }
}
