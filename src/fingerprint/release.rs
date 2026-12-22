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

#[derive(Clone, Debug, Deserialize)]
struct ReleaseApproval {
    release_id: String,
    manifest_sha256: String,
    approved_by: String,
    #[serde(default)]
    approved_scope: String,
}

pub(super) struct SourceMeta {
    pub revoked_ids: BTreeSet<String>,
    pub expected_entries: Option<usize>,
    pub catalog_id: Option<String>,
    pub release_id: Option<String>,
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

fn validate_approval(
    manifest_dir: &Path,
    manifest: &KbReleaseManifest,
    manifest_hash: &str,
) -> Result<(), String> {
    let approval_path = manifest_dir.join("APPROVED.json");
    if !approval_path.is_file() {
        return Err("发布包未获批准：缺少 APPROVED.json".to_string());
    }
    let raw = std::fs::read_to_string(&approval_path)
        .map_err(|e| format!("无法读取 APPROVED.json：{e}"))?;
    let approval: ReleaseApproval =
        serde_json::from_str(&raw).map_err(|e| format!("APPROVED.json 格式非法：{e}"))?;
    if approval.release_id != manifest.release_id
        || approval.manifest_sha256 != manifest_hash
        || approval.approved_by.trim().is_empty()
    {
        return Err("APPROVED.json 与发布清单不一致或缺少批准人".to_string());
    }
    let scope = approval.approved_scope.trim();
    if scope != "local_reference"
        && !scope
            .split([',', ' ', ';'])
            .any(|part| part == "local_reference")
    {
        return Err(
            "APPROVED.json 未批准本地参考用途（approved_scope 需包含 local_reference）".to_string(),
        );
    }
    Ok(())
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
        let manifest_hash = manifest_canonical_hash(&manifest)
            .map_err(|e| failed_status(config, configured_path.clone(), e))?;
        let manifest_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
        validate_approval(manifest_dir, &manifest, &manifest_hash)
            .map_err(|e| failed_status(config, configured_path.clone(), e))?;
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
            catalog_id: resolved.status.catalog_id,
            release_id: resolved.status.release_id,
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

// ---------------------------------------------------------------------------
// Historical KB reference resolution
// ---------------------------------------------------------------------------

fn archive_release_dir(config: &FingerprintConfig, release_id: &str) -> Option<PathBuf> {
    if release_id.is_empty() || release_id == "legacy_unresolved" || release_id.contains('/') {
        return None;
    }
    let path = &config.kb_path;
    let mut roots: Vec<PathBuf> = Vec::new();
    if path.is_dir() {
        roots.push(path.clone());
    } else if let Some(parent) = path.parent() {
        roots.push(parent.to_path_buf());
        if let Some(grand) = parent.parent() {
            roots.push(grand.to_path_buf());
            if let Some(great) = grand.parent() {
                roots.push(great.to_path_buf());
            }
        }
    }
    for root in roots {
        let direct = root.join(release_id);
        if direct.join("manifest.json").is_file() {
            return Some(direct);
        }
        let nested = root.join("releases").join(release_id);
        if nested.join("manifest.json").is_file() {
            return Some(nested);
        }
    }
    None
}

fn current_policy_revoked_ids(config: &FingerprintConfig) -> BTreeSet<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if config.kb_path.is_dir() {
        candidates.push(config.kb_path.join("policy.json"));
    } else if let Some(parent) = config.kb_path.parent() {
        candidates.push(parent.join("policy.json"));
        if let Some(grand) = parent.parent() {
            candidates.push(grand.join("policy.json"));
        }
    }
    for path in candidates {
        if path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(policy) = serde_json::from_str::<KbPolicy>(&raw) {
                    return policy.revoked_ids.into_iter().collect();
                }
            }
        }
    }
    BTreeSet::new()
}

fn resolve_archived_entry(
    config: &FingerprintConfig,
    release_id: &str,
    kb_id: &str,
) -> Result<Option<super::local::KbEntry>, String> {
    let Some(dir) = archive_release_dir(config, release_id) else {
        return Ok(None);
    };
    let manifest_path = dir.join("manifest.json");
    let manifest = read_manifest(&manifest_path)?;
    let manifest_hash = manifest_canonical_hash(&manifest)?;
    if manifest.release_id != release_id {
        return Err("归档发布目录与引用 release_id 不一致".to_string());
    }
    validate_approval(&dir, &manifest, &manifest_hash)?;
    let kb_path = dir.join(&manifest.kb_file);
    let bytes = std::fs::read(&kb_path)
        .map_err(|e| format!("无法读取归档知识库 {}：{e}", kb_path.display()))?;
    if sha256_hex(&bytes) != manifest.kb_sha256 {
        return Err("归档知识库哈希与清单不一致".to_string());
    }
    let text = String::from_utf8(bytes).map_err(|_| "归档知识库不是 UTF-8".to_string())?;
    let entries = super::local::parse_kb_str(&text)?;
    Ok(entries.into_iter().find(|entry| entry.id == kb_id))
}

fn is_reference_revoked(revoked: &BTreeSet<String>, kb_id: &str, revision: Option<i64>) -> bool {
    if revoked.contains(kb_id) {
        return true;
    }
    if let Some(rev) = revision {
        if revoked.contains(&format!("{kb_id}@{rev}"))
            || revoked.contains(&format!("{kb_id}@r{rev}"))
        {
            return true;
        }
    }
    false
}

/// Resolve a fixed KB reference without ever substituting the current
/// release for a different referenced revision.
pub fn resolve_reference(
    config: &FingerprintConfig,
    reference: &crate::types::KbReferenceView,
    authorized: bool,
) -> crate::types::KbReferenceResolution {
    use crate::types::{KbReferenceContent, KbReferenceResolution};
    let forbidden = KbReferenceResolution {
        ref_id: reference.ref_id.clone(),
        status: "forbidden".to_string(),
        kb_id: None,
        release_id: None,
        revision: None,
        content: None,
        note: Some("无权读取该 KB 引用".to_string()),
    };
    if !authorized {
        return forbidden;
    }
    let make_content = |entry: &super::local::KbEntry| KbReferenceContent {
        title: Some(entry.title.clone()),
        summary: Some(entry.summary.clone()),
        excerpt: Some(entry.excerpt.clone()),
        source: Some(entry.source.clone()),
        keywords: entry.keywords.clone(),
    };
    let verified_excerpt = reference.display_excerpt.as_ref().and_then(|excerpt| {
        match reference.display_excerpt_sha256.as_deref() {
            Some(want) if sha256_hex(excerpt.as_bytes()) != want => None,
            _ => Some(excerpt.clone()),
        }
    });
    let excerpt_content = || -> Option<KbReferenceContent> {
        verified_excerpt.clone().map(|excerpt| KbReferenceContent {
            title: None,
            summary: None,
            excerpt: Some(excerpt),
            source: None,
            keywords: Vec::new(),
        })
    };
    let revoked = current_policy_revoked_ids(config);
    let reference_revoked = if reference.legacy_unresolved || reference.kb_revision <= 0 {
        revoked.contains(&reference.kb_id)
    } else {
        is_reference_revoked(&revoked, &reference.kb_id, Some(reference.kb_revision))
    };
    if reference_revoked {
        let content = if reference.legacy_unresolved {
            excerpt_content()
        } else {
            match resolve_archived_entry(config, &reference.release_id, &reference.kb_id) {
                Ok(Some(entry)) => Some(make_content(&entry)),
                _ => excerpt_content(),
            }
        };
        return KbReferenceResolution {
            ref_id: reference.ref_id.clone(),
            status: "withdrawn".to_string(),
            kb_id: Some(reference.kb_id.clone()),
            release_id: if reference.legacy_unresolved {
                None
            } else {
                Some(reference.release_id.clone())
            },
            revision: (!reference.legacy_unresolved).then_some(reference.kb_revision),
            content,
            note: Some("该来源已被当前策略撤回；仅在当前授权范围内按审计显示".to_string()),
        };
    }
    if reference.legacy_unresolved
        || reference.release_id == "legacy_unresolved"
        || reference.kb_revision <= 0
    {
        return KbReferenceResolution {
            ref_id: reference.ref_id.clone(),
            status: "legacy_unresolved".to_string(),
            kb_id: Some(reference.kb_id.clone()),
            release_id: None,
            revision: None,
            content: excerpt_content(),
            note: Some("历史 KB 版本未知，仅保留当时摘录；不映射到当前版本".to_string()),
        };
    }
    match resolve_archived_entry(config, &reference.release_id, &reference.kb_id) {
        Ok(Some(entry)) => KbReferenceResolution {
            ref_id: reference.ref_id.clone(),
            status: "available".to_string(),
            kb_id: Some(reference.kb_id.clone()),
            release_id: Some(reference.release_id.clone()),
            revision: Some(reference.kb_revision),
            content: Some(make_content(&entry)),
            note: None,
        },
        Ok(None) => {
            if verified_excerpt.is_some() {
                KbReferenceResolution {
                    ref_id: reference.ref_id.clone(),
                    status: "excerpt_only".to_string(),
                    kb_id: Some(reference.kb_id.clone()),
                    release_id: Some(reference.release_id.clone()),
                    revision: Some(reference.kb_revision),
                    content: excerpt_content(),
                    note: Some(
                        "原始版本已不可用，仅显示当时保存的摘录；不回退到当前版本".to_string(),
                    ),
                }
            } else {
                KbReferenceResolution {
                    ref_id: reference.ref_id.clone(),
                    status: "missing".to_string(),
                    kb_id: Some(reference.kb_id.clone()),
                    release_id: Some(reference.release_id.clone()),
                    revision: Some(reference.kb_revision),
                    content: None,
                    note: Some("原始版本缺失；不回退到当前版本".to_string()),
                }
            }
        }
        Err(error) => {
            if verified_excerpt.is_some() {
                KbReferenceResolution {
                    ref_id: reference.ref_id.clone(),
                    status: "excerpt_only".to_string(),
                    kb_id: Some(reference.kb_id.clone()),
                    release_id: Some(reference.release_id.clone()),
                    revision: Some(reference.kb_revision),
                    content: excerpt_content(),
                    note: Some(format!("归档版本校验失败，仅显示当时摘录：{error}")),
                }
            } else {
                KbReferenceResolution {
                    ref_id: reference.ref_id.clone(),
                    status: "missing".to_string(),
                    kb_id: Some(reference.kb_id.clone()),
                    release_id: Some(reference.release_id.clone()),
                    revision: Some(reference.kb_revision),
                    content: None,
                    note: Some(format!("归档版本不可用：{error}")),
                }
            }
        }
    }
}
