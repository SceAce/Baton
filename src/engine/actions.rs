//! Engine actions: creation, uploads, messages, controls, retries, restores
//! and candidate human decisions.

use super::{
    apply_budget_adjustment_parts, budget_limit_error_parts, context_digest_tx, limit_info,
    AppState, InitializingGuard,
};
use crate::error::{AppError, AppResult};
use crate::probe::{self, MaterialProbeRequest, ProbeInput};
use crate::snapshots;
use crate::store::{BudgetState, NewMaterial, ProblemRecord};
use crate::types::*;
use crate::util::{
    canonical_json, elapsed_seconds_since, hash_json, is_reworded_request, new_id, now_rfc3339,
    sha256_hex, truncate_chars,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Bounded header prefix kept in memory for large-file classification.
const PROBE_HEADER_BYTES: usize = 1024 * 1024;
/// Streaming buffer for hashing and blob copies.
const STREAM_BUFFER_BYTES: usize = 64 * 1024;

/// One uploaded file. Small files may be held in memory; large HTTP uploads
/// are streamed to a temporary file which is removed automatically on drop.
#[derive(Debug)]
pub struct UploadFile {
    pub filename: String,
    source: UploadFileSource,
}

#[derive(Debug)]
enum UploadFileSource {
    Bytes(Vec<u8>),
    TempFile(TempUploadFile),
}

#[derive(Debug)]
struct TempUploadFile {
    path: PathBuf,
    size: u64,
}

impl TempUploadFile {
    fn new(path: PathBuf, size: u64) -> Self {
        Self { path, size }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn size(&self) -> u64 {
        self.size
    }
}

impl Drop for TempUploadFile {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(
                    path = %self.path.display(),
                    error = %err,
                    "failed to remove upload temp file"
                );
            }
        }
    }
}

impl UploadFile {
    /// Build an in-memory upload (used by internal callers and tests).
    pub fn from_bytes(filename: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            filename: filename.into(),
            source: UploadFileSource::Bytes(bytes.into()),
        }
    }

    /// Adopt a temporary file created by the HTTP upload layer. The file is
    /// deleted when this upload (or the prepared material holding it) drops.
    pub fn from_temp_file(filename: impl Into<String>, path: PathBuf, size: u64) -> Self {
        Self {
            filename: filename.into(),
            source: UploadFileSource::TempFile(TempUploadFile::new(path, size)),
        }
    }

    fn size(&self) -> u64 {
        match &self.source {
            UploadFileSource::Bytes(bytes) => bytes.len() as u64,
            UploadFileSource::TempFile(temp) => temp.size(),
        }
    }
}

#[derive(Debug, Default)]
pub struct CreateProblemParams {
    pub request_id: Option<String>,
    pub target: String,
    pub title: Option<String>,
    pub private_markers: Vec<String>,
    pub allow_external: bool,
    pub files: Vec<UploadFile>,
    pub max_cost_usd: Option<f64>,
    pub max_wall_seconds: Option<u64>,
}

enum PreparedPayload {
    Bytes(Vec<u8>),
    TempFile(TempUploadFile),
}

struct PreparedFile {
    material: NewMaterial,
    payload: PreparedPayload,
}

fn map_file_reject(reject: FileReject) -> AppError {
    match reject.code.as_str() {
        "empty_file" | "invalid_filename" => AppError::bad_request(reject.code, reject.message),
        "file_too_large" => AppError::payload_too_large(reject.message),
        "unknown_format" => AppError::unsupported_media_type(reject.code, reject.message),
        _ => AppError::bad_request(reject.code, reject.message),
    }
}

fn validate_text_field(
    name: &str,
    value: &str,
    max_chars: usize,
    allow_empty: bool,
) -> AppResult<String> {
    let trimmed = value.trim();
    if !allow_empty && trimmed.is_empty() {
        return Err(AppError::bad_request(
            "invalid_field",
            format!("{name} 不能为空"),
        ));
    }
    if trimmed.chars().count() > max_chars {
        return Err(AppError::bad_request(
            "invalid_field",
            format!("{name} 过长（最多 {max_chars} 个字符）"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_budget_overrides(
    max_cost_usd: Option<f64>,
    max_wall_seconds: Option<u64>,
) -> AppResult<()> {
    if let Some(cost) = max_cost_usd {
        if !cost.is_finite() || cost < 0.0 {
            return Err(AppError::bad_request(
                "invalid_budget",
                "max_cost_usd 必须是非负有限数字",
            ));
        }
    }
    let _ = max_wall_seconds;
    Ok(())
}

fn sanitize_markers(markers: Vec<String>) -> AppResult<Vec<String>> {
    if markers.len() > 50 {
        return Err(AppError::bad_request(
            "invalid_private_markers",
            "私有标记最多 50 个",
        ));
    }
    let mut out = Vec::new();
    for marker in markers {
        let trimmed = marker.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_private_markers",
                "单个私有标记最多 200 个字符",
            ));
        }
        if !out.iter().any(|m: &String| m == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn derive_title(title: Option<String>, target: &str, files: &[UploadFile]) -> String {
    if let Some(t) = title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, 120);
        }
    }
    if let Some(f) = files.first() {
        return truncate_chars(&f.filename, 120);
    }
    let first_line = target.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        "未命名题目".to_string()
    } else {
        truncate_chars(first_line, 48)
    }
}

async fn write_blob_atomic(state: &Arc<AppState>, sha256: &str, bytes: &[u8]) -> AppResult<()> {
    let dir = state.data_dir().join("blobs");
    tokio::fs::create_dir_all(&dir).await?;
    let target = state.store.blob_path(sha256);
    if target.exists() {
        return Ok(());
    }
    let tmp = dir.join(format!(".tmp-{}", new_id("blob")));
    tokio::fs::write(&tmp, bytes).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o444)).await;
    }
    match tokio::fs::rename(&tmp, &target).await {
        Ok(_) => Ok(()),
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            if target.exists() {
                Ok(())
            } else {
                Err(AppError::internal(format!("保存附件副本失败：{err}")))
            }
        }
    }
}

/// Stream a large uploaded temp file into `blobs/<sha256>` without loading it
/// into memory, verifying size and SHA-256 while copying.
async fn write_blob_from_file(
    state: &Arc<AppState>,
    sha256: &str,
    expected_size: u64,
    source: &Path,
) -> AppResult<()> {
    let dir = state.data_dir().join("blobs");
    tokio::fs::create_dir_all(&dir).await?;
    let target = state.store.blob_path(sha256);
    if target.exists() {
        return Ok(());
    }
    let tmp = dir.join(format!(".tmp-{}", new_id("blob")));
    let tmp_cleanup = tmp.clone();
    let source = source.to_path_buf();
    let expected_sha = sha256.to_string();
    let target_for_copy = target.clone();
    let join = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut reader =
            std::fs::File::open(&source).map_err(|err| format!("打开上传临时文件失败：{err}"))?;
        let mut writer =
            std::fs::File::create(&tmp).map_err(|err| format!("创建附件临时副本失败：{err}"))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; STREAM_BUFFER_BYTES];
        let mut total: u64 = 0;
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|err| format!("读取上传临时文件失败：{err}"))?;
            if n == 0 {
                break;
            }
            total = total
                .checked_add(n as u64)
                .ok_or_else(|| "保存附件副本失败：文件大小溢出".to_string())?;
            hasher.update(&buffer[..n]);
            writer
                .write_all(&buffer[..n])
                .map_err(|err| format!("写入附件临时副本失败：{err}"))?;
        }
        writer
            .sync_all()
            .map_err(|err| format!("同步附件临时副本失败：{err}"))?;
        drop(writer);
        if total != expected_size {
            return Err(format!(
                "保存附件副本失败：大小校验不一致（记录 {} 字节，实际 {} 字节）",
                expected_size, total
            ));
        }
        let actual_sha = crate::util::hex_encode(&hasher.finalize());
        if actual_sha != expected_sha {
            return Err("保存附件副本失败：sha256 校验不一致".to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o444));
        }
        match std::fs::rename(&tmp, &target_for_copy) {
            Ok(()) => Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                if target_for_copy.exists() {
                    Ok(())
                } else {
                    Err(format!("保存附件副本失败：{err}"))
                }
            }
        }
    })
    .await;
    let outcome = match join {
        Ok(result) => result,
        Err(err) => Err(format!("保存附件副本任务失败：{err}")),
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(message) => {
            let _ = tokio::fs::remove_file(&tmp_cleanup).await;
            Err(AppError::internal(message))
        }
    }
}

/// Read at most [`PROBE_HEADER_BYTES`] and compute the streaming SHA-256 and
/// real size of a temp file in one blocking pass.
async fn read_head_and_hash(path: &Path) -> AppResult<(Vec<u8>, u64, String)> {
    let source = path.to_path_buf();
    let join = tokio::task::spawn_blocking(move || -> std::io::Result<(Vec<u8>, u64, String)> {
        let mut file = std::fs::File::open(&source)?;
        let mut head = Vec::with_capacity(PROBE_HEADER_BYTES.min(STREAM_BUFFER_BYTES));
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; STREAM_BUFFER_BYTES];
        let mut total: u64 = 0;
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            if head.len() < PROBE_HEADER_BYTES {
                let take = (PROBE_HEADER_BYTES - head.len()).min(n);
                head.extend_from_slice(&buffer[..take]);
            }
            total = total.checked_add(n as u64).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "文件大小溢出")
            })?;
            hasher.update(&buffer[..n]);
        }
        Ok((head, total, crate::util::hex_encode(&hasher.finalize())))
    })
    .await
    .map_err(|err| AppError::internal(format!("读取上传文件任务失败：{err}")))?;
    join.map_err(|err| AppError::internal(format!("读取上传文件失败：{err}")))
}

fn small_prepared_file(
    filename: &str,
    bytes: Vec<u8>,
    target: &str,
    allow_external: bool,
    max_upload_bytes: usize,
) -> AppResult<PreparedFile> {
    let meta = probe::classify_metadata(filename, &bytes, bytes.len() as u64, max_upload_bytes)
        .map_err(map_file_reject)?;
    let material_id = new_id("mat");
    let probe_result = probe::probe_material(&ProbeInput {
        material_id: &material_id,
        filename: &meta.filename,
        kind: meta.kind,
        mime: &meta.mime,
        bytes: &bytes,
        target: Some(target),
        provided_info: Vec::new(),
    });
    let size = bytes.len() as u64;
    let material = NewMaterial {
        id: material_id,
        filename: meta.filename,
        sha256: probe_result.sha256.clone(),
        size,
        kind: meta.kind,
        mime: meta.mime,
        encoding: probe_result.encoding.clone(),
        share_allowed: allow_external,
        probe: probe_result,
    };
    Ok(PreparedFile {
        material,
        payload: PreparedPayload::Bytes(bytes),
    })
}

async fn large_prepared_file(
    filename: &str,
    temp: TempUploadFile,
    target: &str,
    allow_external: bool,
    max_upload_bytes: usize,
) -> AppResult<PreparedFile> {
    let (head, size, sha256) = read_head_and_hash(temp.path()).await?;
    let meta = probe::classify_metadata(filename, &head, size, max_upload_bytes)
        .map_err(map_file_reject)?;
    let material_id = new_id("mat");
    let probe_result = probe::probe_material_large(&probe::LargeProbeInput {
        material_id: &material_id,
        filename: &meta.filename,
        kind: meta.kind,
        mime: &meta.mime,
        head: &head,
        size,
        sha256: &sha256,
        target: Some(target),
        provided_info: Vec::new(),
    });
    let material = NewMaterial {
        id: material_id,
        filename: meta.filename,
        sha256,
        size,
        kind: meta.kind,
        mime: meta.mime,
        encoding: probe_result.encoding.clone(),
        share_allowed: allow_external,
        probe: probe_result,
    };
    Ok(PreparedFile {
        material,
        payload: PreparedPayload::TempFile(temp),
    })
}

async fn prepare_files(
    state: &Arc<AppState>,
    target: &str,
    files: Vec<UploadFile>,
    allow_external: bool,
) -> AppResult<Vec<PreparedFile>> {
    if files.len() > state.config.max_files_per_upload {
        return Err(AppError::bad_request(
            "too_many_files",
            format!("一次最多上传 {} 个附件", state.config.max_files_per_upload),
        ));
    }
    let total_bytes: u64 = files
        .iter()
        .map(UploadFile::size)
        .fold(0u64, u64::saturating_add);
    if state.config.max_upload_bytes > 0 && total_bytes > state.config.max_upload_bytes as u64 {
        return Err(AppError::payload_too_large(format!(
            "本次上传的附件总大小为 {} 字节，超过单次上传上限 {} 字节",
            total_bytes, state.config.max_upload_bytes
        )));
    }
    let mut seen_names = HashSet::new();
    let mut prepared = Vec::new();
    let probe_limit = state.config.probe_in_memory_limit_bytes;
    for file in files {
        let UploadFile { filename, source } = file;
        let normalized = crate::util::normalize_filename(&filename)
            .map_err(|msg| AppError::bad_request("invalid_filename", msg))?;
        if !seen_names.insert(normalized.clone()) {
            return Err(AppError::bad_request(
                "duplicate_filename",
                format!("同一次上传中出现重复文件名：{normalized}"),
            ));
        }
        let prepared_file = match source {
            UploadFileSource::Bytes(bytes) => small_prepared_file(
                &filename,
                bytes,
                target,
                allow_external,
                state.config.max_upload_bytes,
            )?,
            UploadFileSource::TempFile(temp) => {
                if temp.size() > probe_limit {
                    large_prepared_file(
                        &filename,
                        temp,
                        target,
                        allow_external,
                        state.config.max_upload_bytes,
                    )
                    .await?
                } else {
                    let bytes = tokio::fs::read(temp.path()).await.map_err(|err| {
                        AppError::internal(format!("读取上传临时文件失败：{err}"))
                    })?;
                    // `temp` drops at the end of this arm, removing the temp
                    // file now that the bytes are in memory.
                    small_prepared_file(
                        &filename,
                        bytes,
                        target,
                        allow_external,
                        state.config.max_upload_bytes,
                    )?
                }
            }
        };
        prepared.push(prepared_file);
    }
    Ok(prepared)
}

async fn write_prepared_blob(state: &Arc<AppState>, prepared: &PreparedFile) -> AppResult<()> {
    match &prepared.payload {
        PreparedPayload::Bytes(bytes) => {
            write_blob_atomic(state, &prepared.material.sha256, bytes).await
        }
        PreparedPayload::TempFile(temp) => {
            write_blob_from_file(
                state,
                &prepared.material.sha256,
                prepared.material.size,
                temp.path(),
            )
            .await
        }
    }
}

fn create_request_hash(params: &CreateProblemParams, prepared: &[PreparedFile]) -> String {
    let mut files: Vec<(String, String, bool)> = prepared
        .iter()
        .map(|p| {
            (
                p.material.filename.clone(),
                p.material.sha256.clone(),
                p.material.share_allowed,
            )
        })
        .collect();
    files.sort();
    let mut markers = params.private_markers.clone();
    markers.sort();
    markers.dedup();
    let value = json!({
        "target": params.target.trim(),
        "title": params.title.as_deref().map(|t| t.trim()).unwrap_or(""),
        "allow_external": params.allow_external,
        "private_markers": markers,
        "max_cost_usd": params.max_cost_usd,
        "max_wall_seconds": params.max_wall_seconds,
        "files": files,
    });
    sha256_hex(canonical_json(&value).as_bytes())
}

fn upload_request_hash(
    problem_id: &str,
    allow_external: bool,
    prepared: &[PreparedFile],
) -> String {
    let mut files: Vec<(String, String)> = prepared
        .iter()
        .map(|p| (p.material.filename.clone(), p.material.sha256.clone()))
        .collect();
    files.sort();
    let value = json!({
        "problem_id": problem_id,
        "allow_external": allow_external,
        "files": files,
    });
    sha256_hex(canonical_json(&value).as_bytes())
}

fn merge_initial_candidates(
    target: &mut FingerprintResult,
    extra: FingerprintResult,
    max_candidates: usize,
) {
    let mut by_id: HashMap<String, crate::types::FingerprintCandidate> = HashMap::new();
    let mut push = |candidate: crate::types::FingerprintCandidate| {
        let kb_id = candidate.kb_id.clone();
        if let Some(existing) = by_id.get_mut(&kb_id) {
            for field in &candidate.matched_fields {
                if !existing.matched_fields.contains(field) {
                    existing.matched_fields.push(field.clone());
                }
            }
            if candidate.score > existing.score {
                existing.score = candidate.score;
                existing.title = candidate.title;
                existing.source = candidate.source;
                existing.excerpt = candidate.excerpt;
                if candidate.material_version_id.is_some() {
                    existing.material_version_id = candidate.material_version_id;
                }
            }
        } else {
            by_id.insert(kb_id, candidate);
        }
    };
    for candidate in target.candidates.drain(..) {
        push(candidate);
    }
    for candidate in extra.candidates {
        push(candidate);
    }
    let mut merged: Vec<_> = by_id.into_values().collect();
    merged.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.kb_id.cmp(&right.kb_id))
    });
    merged.truncate(max_candidates.max(1));
    if target.status == ModuleStatus::NoMatch && !merged.is_empty() {
        target.status = ModuleStatus::Ok;
    }
    target.candidates = merged;
}

async fn ensure_initial_fingerprints(state: &Arc<AppState>, problem_id: &str) {
    let Ok(snapshot) = state.load_state(problem_id).await else {
        return;
    };
    let Ok(Some(record)) = state.store.get_problem_record(problem_id).await else {
        return;
    };
    let policy = record.policy(&state.config.global_private_markers);
    let existing: HashSet<String> = snapshot
        .fingerprints
        .iter()
        .filter(|f| f.kind == "initial")
        .filter_map(|f| f.material_id.clone())
        .collect();
    let effective_config = state.config_runtime.effective_snapshot();
    let probe_enabled = effective_config.probe.enabled
        && !matches!(effective_config.workflow.mode, PlannerMode::Mock)
        && !effective_config.mock_override
        && effective_config
            .roles
            .get(crate::llm::Role::Exploration)
            .is_some();
    let probe_router = if probe_enabled {
        Some(Arc::new(effective_config.effective_router()))
    } else {
        None
    };
    let external_fingerprint = state.fingerprint.uses_external_backend();
    for m in &snapshot.materials {
        if existing.contains(&m.id) {
            continue;
        }
        if external_fingerprint || probe_enabled {
            if let Ok(Some(fresh)) = state.store.get_problem_record(problem_id).await {
                if limit_info(&fresh).cost_reached {
                    tracing::info!(
                        problem_id = %problem_id,
                        "cost limit reached; skipping remaining initial fingerprint calls"
                    );
                    break;
                }
            }
        }
        let local_text = if m.kind == MaterialKind::Text || m.probe.text.is_some() {
            super::read_blob_text_prefix(
                &state.store.blob_path(&m.sha256),
                super::FINGERPRINT_TEXT_PREFIX_BYTES,
            )
            .await
            .map(|text| {
                text.chars()
                    .take(super::FINGERPRINT_TEXT_PREFIX_CHARS)
                    .collect::<String>()
            })
        } else {
            None
        };
        let input = FingerprintInput {
            problem_id: problem_id.to_string(),
            material_id: m.id.clone(),
            filename: m.filename.clone(),
            sha256: m.sha256.clone(),
            kind: m.kind,
            size: m.size,
            probe: m.probe.clone(),
            local_text: local_text.clone(),
            share_allowed: m.share_allowed,
        };
        let mut probe_query: Option<String> = None;
        let mut extra_usage: Option<ModelUsage> = None;
        let mut extra_external_calls = 0u64;
        if let Some(router) = probe_router.as_ref() {
            let request = MaterialProbeRequest {
                goal: &record.target,
                filename: &m.filename,
                kind: m.kind,
                mime: &m.mime,
                size: m.size,
                probe: &m.probe,
                excerpt: if m.share_allowed {
                    local_text.as_deref()
                } else {
                    None
                },
                focus: None,
                policy: &policy,
            };
            let probe_result =
                probe::analyze_material(&effective_config.probe, router, &request).await;
            extra_external_calls = probe_result.external_calls;
            extra_usage = probe_result.usage.clone();
            if let Some(analysis) = probe_result.analysis.as_ref() {
                let mut parts: Vec<String> = Vec::new();
                if !analysis.fingerprint_text.trim().is_empty() {
                    parts.push(analysis.fingerprint_text.trim().to_string());
                }
                for query in &analysis.knowledge_queries {
                    if !query.trim().is_empty() {
                        parts.push(query.trim().to_string());
                    }
                }
                if !parts.is_empty() {
                    probe_query = Some(truncate_chars(&parts.join("\n"), 8000));
                }
                tracing::debug!(
                    problem_id = %problem_id,
                    material_id = %m.id,
                    "model probe produced analysis for initial fingerprint"
                );
            } else if let Some(error) = &probe_result.error {
                tracing::info!(
                    problem_id = %problem_id,
                    material_id = %m.id,
                    error = %error,
                    "model probe unavailable for initial fingerprint"
                );
            }
        }
        let mut result = state.fingerprint.match_material(&input, &policy).await;
        if let Some(query_text) = probe_query.as_deref() {
            let probe_match = state.fingerprint.match_text(query_text, &policy).await;
            if let Some(usage) = probe_match.usage.as_ref() {
                match extra_usage.as_mut() {
                    Some(existing) => existing.merge_from(usage),
                    None => extra_usage = Some(usage.clone()),
                }
            }
            extra_external_calls = extra_external_calls.saturating_add(probe_match.external_calls);
            merge_initial_candidates(
                &mut result,
                probe_match,
                effective_config.fingerprint.max_candidates,
            );
        }
        let mut merged_usage = result.usage.clone();
        if let Some(extra) = extra_usage {
            match merged_usage.as_mut() {
                Some(existing) => existing.merge_from(&extra),
                None => merged_usage = Some(extra),
            }
        }
        let external_calls = result.external_calls.saturating_add(extra_external_calls);
        result.usage = merged_usage.clone();
        result.external_calls = external_calls;
        let usage = result.usage.clone();
        if usage.is_some() || external_calls > 0 {
            if let Err(err) = state
                .store
                .record_usage(problem_id, usage.as_ref(), external_calls)
                .await
            {
                tracing::warn!(
                    problem_id = %problem_id,
                    error = %err,
                    "failed to record initial fingerprint usage"
                );
            }
        }
        for c in &mut result.candidates {
            if c.material_version_id.is_none() {
                c.material_version_id = Some(m.id.clone());
            }
        }
        let view = FingerprintView {
            id: new_id("fpr"),
            problem_id: problem_id.to_string(),
            material_id: Some(m.id.clone()),
            kind: "initial".to_string(),
            task_id: None,
            attempt_id: None,
            status: result.status,
            backend: result.backend,
            candidates: result.candidates,
            error: result.error,
            created_at: now_rfc3339(),
        };
        if let Err(err) = state.store.add_fingerprint(&view).await {
            tracing::warn!(problem_id = %problem_id, error = %err, "failed to persist initial fingerprint");
        }
    }
}

impl AppState {
    pub async fn create_problem(
        self: &Arc<Self>,
        mut params: CreateProblemParams,
    ) -> AppResult<CreateProblemResponse> {
        let target = validate_text_field("目标", &params.target, 20_000, false)?;
        if !params.files.is_empty() {
            // validate file count early for a clearer error
            if params.files.len() > self.config.max_files_per_upload {
                return Err(AppError::bad_request(
                    "too_many_files",
                    format!("一次最多上传 {} 个附件", self.config.max_files_per_upload),
                ));
            }
        }
        validate_budget_overrides(params.max_cost_usd, params.max_wall_seconds)?;
        let private_markers = sanitize_markers(params.private_markers.clone())?;
        let title = match &params.title {
            Some(t) => validate_text_field("标题", t, 200, true)?,
            None => String::new(),
        };
        let title = derive_title(
            if title.is_empty() { None } else { Some(title) },
            &target,
            &params.files,
        );
        let files = std::mem::take(&mut params.files);
        let prepared = prepare_files(self, &target, files, params.allow_external).await?;
        let request_hash = create_request_hash(&params, &prepared);
        let request_id = params
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("req"));
        if request_id.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_request_id",
                "request_id 过长（最多 200 字符）",
            ));
        }

        // Idempotency: identical request returns the existing problem; same id
        // with different content is a conflict.
        if let Some(existing) = self
            .store
            .get_problem_record_by_request(&request_id)
            .await?
        {
            if existing.request_hash.as_deref() == Some(request_hash.as_str()) {
                let state = self.load_state(&existing.id).await?;
                return Ok(CreateProblemResponse {
                    problem_id: existing.id,
                    replayed: true,
                    state,
                });
            }
            return Err(AppError::conflict(
                "request_id_conflict",
                "相同请求编号对应的创建内容不同，请更换 request_id",
            ));
        }

        let max_cost_usd = params.max_cost_usd.or(self.config.limits.max_cost_usd);
        let max_wall_seconds = params
            .max_wall_seconds
            .or(self.config.limits.max_wall_seconds);
        let now = now_rfc3339();
        let problem_id = new_id("prb");
        let record = ProblemRecord {
            id: problem_id.clone(),
            request_id: Some(request_id),
            request_hash: Some(request_hash),
            title,
            target,
            target_revision: 1,
            status: ProblemStatus::Running,
            control_version: 1,
            control_epoch: 0,
            waiting: None,
            outcome: None,
            completion: None,
            private_markers,
            budget: BudgetState::initial(max_cost_usd, max_wall_seconds, &now),
            usage: UsageView::default(),
            state: FactState::default(),
            input_revision: 1,
            decided_revision: 0,
            retry_granted: false,
            created_at: now.clone(),
            updated_at: now.clone(),
            last_event_seq: 0,
            min_event_seq: 1,
        };
        for p in &prepared {
            write_prepared_blob(self, p).await?;
        }
        let materials: Vec<NewMaterial> = prepared.into_iter().map(|p| p.material).collect();
        let guard = InitializingGuard::new(self.runtime.clone(), &problem_id);
        let (pid, replayed) = self.store.create_problem(&record, &materials).await?;
        if replayed {
            drop(guard);
            let state = self.load_state(&pid).await?;
            return Ok(CreateProblemResponse {
                problem_id: pid,
                replayed: true,
                state,
            });
        }
        ensure_initial_fingerprints(self, &pid).await;
        drop(guard);
        self.store.notify();
        let state = self.load_state(&pid).await?;
        Ok(CreateProblemResponse {
            problem_id: pid,
            replayed: false,
            state,
        })
    }

    pub async fn upload_materials(
        self: &Arc<Self>,
        problem_id: &str,
        request_id: Option<String>,
        allow_external: bool,
        files: Vec<UploadFile>,
    ) -> AppResult<ProblemState> {
        let Some(record) = self.store.get_problem_record(problem_id).await? else {
            return Err(AppError::not_found("problem_not_found", "题目不存在"));
        };
        if record.status.is_finished() {
            return Err(AppError::conflict(
                "problem_finished",
                "题目已结束，不能再补充材料",
            ));
        }
        if files.is_empty() {
            return Err(AppError::bad_request("no_files", "请选择至少一个附件"));
        }
        let prepared = prepare_files(self, &record.target, files, allow_external).await?;
        let request_id = request_id
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("mreq"));
        if request_id.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_request_id",
                "request_id 过长（最多 200 字符）",
            ));
        }
        let payload_hash = upload_request_hash(problem_id, allow_external, &prepared);
        for p in &prepared {
            write_prepared_blob(self, p).await?;
        }
        let materials: Vec<NewMaterial> = prepared.into_iter().map(|p| p.material).collect();
        let guard = InitializingGuard::new(self.runtime.clone(), problem_id);
        let (_all_ids, new_ids, replayed) = self
            .store
            .add_materials(problem_id, &request_id, &payload_hash, &materials)
            .await?;
        if !replayed {
            ensure_initial_fingerprints(self, problem_id).await;
            self.apply_material_effects(problem_id, new_ids.len())
                .await?;
        }
        drop(guard);
        self.store.notify();
        self.load_state(problem_id).await
    }

    pub(crate) async fn apply_material_effects(
        self: &Arc<Self>,
        problem_id: &str,
        new_material_count: usize,
    ) -> AppResult<()> {
        let Some(record_before) = self.store.get_problem_record(problem_id).await? else {
            return Ok(());
        };
        let budget_reached_before =
            limit_info(&record_before).cost_reached || limit_info(&record_before).time_reached;
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let result = self
            .store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                let change_set_id = new_id("chs");
                let row = tx
                    .query_row(
                        "SELECT status, control_version, input_revision, waiting_json FROM problems WHERE id=?1",
                        params![pid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, i64>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, Option<String>>(3)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((status, version, input_revision, waiting_json)) = row else {
                    return Ok(());
                };
                let waiting_reason: Option<WaitingReason> =
                    waiting_json.and_then(|raw| serde_json::from_str(&raw).ok());
                if matches!(status.as_str(), "stopping" | "completed" | "ended") {
                    return Ok(());
                }
                if status == "stopped" {
                    // Store the material without starting anything; the next
                    // explicit restart will consider it.
                    if new_material_count > 0 {
                        tx.execute(
                            "UPDATE problems SET input_revision=input_revision+1, model_retry_count=0, updated_at=?1 WHERE id=?2",
                            params![now, pid],
                        )?;
                        crate::store::Store::append_event_tx(
                            tx,
                            &pid,
                            "material_stored",
                            json!({"message": "题目已停止，新材料已保存；重新启动后生效"}),
                            retention,
                            &now,
                        )?;
                    }
                    return Ok(());
                }

                // Materials sorted newest first.
                let mut mats: Vec<(String, String, String, i64, String)> = Vec::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT id, filename, sha256, version_no, kind FROM materials WHERE problem_id=?1 ORDER BY version_no DESC, id ASC",
                    )?;
                    let rows = stmt.query_map(params![pid], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    })?;
                    for row in rows {
                        mats.push(row?);
                    }
                }
                let mut waiting: Vec<(String, String, String, Option<String>, i64)> = Vec::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT id, kind, requirements_json, current_attempt_id, attempt_count FROM tasks WHERE problem_id=?1 AND status='waiting_material' ORDER BY created_at ASC",
                    )?;
                    let rows = stmt.query_map(params![pid], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    })?;
                    for row in rows {
                        waiting.push(row?);
                    }
                }

                let mut requeued_tasks = Vec::new();
                let mut requeued_attempts = Vec::new();
                for (task_id, kind_s, reqs_json, _current_attempt, attempt_count) in &waiting {
                    let reqs: Vec<MaterialRequirement> =
                        serde_json::from_str(reqs_json).unwrap_or_default();
                    if reqs.is_empty() {
                        continue;
                    }
                    let mut versions = Vec::new();
                    let mut complete = true;
                    for req in &reqs {
                        let mut matches: Vec<&(String, String, String, i64, String)> = mats
                            .iter()
                            .filter(|(_, filename, sha, _, _)| {
                                filename == &req.name
                                    && req
                                        .sha256
                                        .as_deref()
                                        .map(|want| sha == want)
                                        .unwrap_or(true)
                            })
                            .collect();
                        matches.sort_by_key(|(_, _, _, ver, _)| std::cmp::Reverse(*ver));
                        if let Some(m) = matches.first() {
                            versions.push(m.0.clone());
                        } else {
                            complete = false;
                            break;
                        }
                    }
                    if !complete {
                        continue;
                    }
                    versions.sort();
                    versions.dedup();
                    let kind = crate::store::parse_task_kind(kind_s).unwrap_or(TaskKind::Inspect);
                    if reqs.is_empty() && kind.uses_materials() {
                        let mut seen = HashSet::new();
                        for (id, filename, _, _, _) in &mats {
                            if seen.insert(filename.clone()) {
                                versions.push(id.clone());
                            }
                        }
                        versions.sort();
                        versions.dedup();
                    }
                    let attempt_no = attempt_count + 1;
                    let attempt_id = new_id("att");
                    let workspace_path = format!("problems/{pid}/attempts/{attempt_id}/workspace");
                    let log_path = format!("problems/{pid}/attempts/{attempt_id}/attempt.log");
                    tx.execute(
                        "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, created_at)
                         VALUES (?1,?2,?3,?4,'queued',?5,?6,?7,?8)",
                        params![
                            attempt_id,
                            task_id,
                            pid,
                            attempt_no,
                            workspace_path,
                            log_path,
                            serde_json::to_string(&versions).unwrap_or_else(|_| "[]".into()),
                            now
                        ],
                    )?;
                    tx.execute(
                        "UPDATE tasks SET current_attempt_id=?1, attempt_count=?2, status='queued', updated_at=?3 WHERE id=?4",
                        params![attempt_id, attempt_no, now, task_id],
                    )?;
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "task_requeued",
                        json!({
                            "task_id": task_id,
                            "attempt_id": attempt_id,
                            "attempt_no": attempt_no,
                            "reason": "material_supplied",
                        }),
                        retention,
                        &now,
                    )?;
                    requeued_tasks.push(task_id.clone());
                    requeued_attempts.push(attempt_id);
                }

                // Suppress pending missing-material reports; they are
                // represented by task blockers and must not trigger a model
                // round while waiting.
                tx.execute(
                    "UPDATE reports SET processed_round=0, processed_run_id=NULL WHERE problem_id=?1 AND processed_round IS NULL AND late=0 AND status='waiting_material'",
                    params![pid],
                )?;

                let pending_messages: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM messages WHERE problem_id=?1 AND processed_round IS NULL",
                    params![pid],
                    |r| r.get(0),
                )?;
                let pending_reports: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM reports WHERE problem_id=?1 AND processed_round IS NULL AND late=0",
                    params![pid],
                    |r| r.get(0),
                )?;
                let requeued = !requeued_tasks.is_empty();

                let mut new_input_revision = input_revision;
                let mut new_decided: Option<i64> = None;
                if requeued {
                    // Only affected tasks are re-evaluated. If no other input
                    // is pending, consume revisions so no model round starts
                    // before those reports arrive.
                    if pending_messages == 0 && pending_reports == 0 {
                        new_decided = Some(input_revision);
                    }
                } else if new_material_count > 0 {
                    new_input_revision += 1;
                }

                // Recompute whether limits are reached from current values.
                let cost_spent: f64 = tx.query_row(
                    "SELECT cost_spent_usd FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )?;
                let budget_json: String = tx.query_row(
                    "SELECT budget_json FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )?;
                let budget_reached = budget_reached_now(&budget_json, cost_spent) || budget_reached_before;
                let mut new_status = status.clone();
                let mut new_version = version;
                if status == "waiting_user" && !budget_reached {
                    new_status = "running".to_string();
                    new_version = version + 1;
                }
                tx.execute(
                    "UPDATE problems SET status=?1, control_version=?2, input_revision=?3, decided_revision=COALESCE(?4, decided_revision), waiting_json=CASE WHEN ?1='running' THEN NULL ELSE waiting_json END, model_retry_count=CASE WHEN ?7 > 0 THEN 0 ELSE model_retry_count END, updated_at=?5 WHERE id=?6",
                    params![
                        new_status,
                        new_version,
                        new_input_revision,
                        new_decided,
                        now,
                        pid,
                        new_material_count as i64
                    ],
                )?;
                if new_status != status {
                    let mut status_change = crate::store::StateChangeInput::new(
                        "engine",
                        "engine",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:{status}@v{version}"));
                    status_change.after_ref =
                        Some(format!("status:{new_status}@v{new_version}"));
                    status_change.reason_code = Some("auto_resume_material".to_string());
                    status_change.change_set_id = Some(change_set_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                    if new_status != "waiting_user" {
                        if let Some(reason) = &waiting_reason {
                            crate::store::resolve_open_blockers_for_reason_tx(
                                tx,
                                &pid,
                                reason.code.as_str(),
                                "engine",
                                "engine",
                                "engine",
                                "material_added",
                                "补交材料后清除对应的等待条件",
                                None,
                                Some(&change_set_id),
                                &now,
                            )?;
                        }
                    }
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "control_changed",
                        json!({"action": "auto_resume_material", "status": new_status, "control_version": new_version}),
                        retention,
                        &now,
                    )?;
                }
                if !requeued_attempts.is_empty() {
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "tasks_requeued",
                        json!({
                            "task_ids": requeued_tasks,
                            "attempt_ids": requeued_attempts,
                            "message": "已补交材料，只重新评估受影响的任务",
                        }),
                        retention,
                        &now,
                    )?;
                }
                Ok(())
            })
            .await;
        if result.is_ok() && new_material_count > 0 {
            // New material is fresh evidence: do not hold the next round
            // behind a pending report batch wait.
            self.runtime.clear_batch_wait(problem_id);
            self.runtime.request_batch_bypass(problem_id);
        }
        result?;
        Ok(())
    }
}

fn budget_reached_now(budget_json: &str, cost_spent_usd: f64) -> bool {
    let budget: BudgetState = serde_json::from_str(budget_json).unwrap_or(BudgetState {
        max_cost_usd: None,
        max_wall_seconds: None,
        window_started_at: String::new(),
    });
    let cost_reached = budget
        .max_cost_usd
        .map(|max| cost_spent_usd >= max)
        .unwrap_or(false);
    let elapsed = if budget.window_started_at.is_empty() {
        0
    } else {
        elapsed_seconds_since(&budget.window_started_at)
    };
    let time_reached = budget
        .max_wall_seconds
        .map(|max| elapsed >= max)
        .unwrap_or(false);
    cost_reached || time_reached
}

// ---------------------------------------------------------------------------
// Transaction helpers shared by actions
// ---------------------------------------------------------------------------

struct ProblemTxState {
    status: String,
    control_version: i64,
    control_epoch: i64,
    input_revision: i64,
    retry_granted: bool,
    waiting: Option<WaitingReason>,
    budget: BudgetState,
    cost_spent_usd: f64,
    target_revision: i64,
}

fn load_problem_tx_state(
    tx: &Transaction<'_>,
    problem_id: &str,
) -> AppResult<Option<ProblemTxState>> {
    let row = tx
        .query_row(
            "SELECT status, control_version, control_epoch, input_revision, retry_granted, waiting_json, budget_json, cost_spent_usd, target_revision, created_at FROM problems WHERE id=?1",
            params![problem_id],
            |r| {
                let waiting_json: Option<String> = r.get(5)?;
                let budget_json: String = r.get(6)?;
                let created_at: String = r.get(9)?;
                let mut budget: BudgetState = serde_json::from_str(&budget_json).unwrap_or(BudgetState {
                    max_cost_usd: None,
                    max_wall_seconds: None,
                    window_started_at: created_at.clone(),
                });
                if budget.window_started_at.is_empty() {
                    budget.window_started_at = created_at;
                }
                Ok(ProblemTxState {
                    status: r.get(0)?,
                    control_version: r.get(1)?,
                    control_epoch: r.get(2)?,
                    input_revision: r.get(3)?,
                    retry_granted: r.get::<_, i64>(4)? != 0,
                    waiting: waiting_json.and_then(|s| serde_json::from_str::<WaitingReason>(&s).ok()),
                    budget,
                    cost_spent_usd: r.get(7)?,
                    target_revision: r.get(8)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn stale_control_error(version: i64, status: &str) -> AppError {
    AppError::conflict("stale_control_version", "页面状态已过期，请先刷新后再操作")
        .with_details(json!({"control_version": version, "status": status}))
}

fn record_idempotency_tx(
    tx: &Transaction<'_>,
    request_id: Option<&str>,
    scope: &str,
    problem_id: &str,
    payload_hash: &str,
    now: &str,
) -> AppResult<bool> {
    let Some(rid) = request_id.map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT scope, problem_id, payload_hash FROM idempotency_requests WHERE request_id=?1",
            params![rid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((s, p, h)) = existing {
        if s == scope && p == problem_id && h == payload_hash {
            return Ok(true);
        }
        return Err(AppError::conflict(
            "request_id_conflict",
            "相同请求编号被用于了不同的操作或内容",
        ));
    }
    tx.execute(
        "INSERT INTO idempotency_requests(request_id, scope, problem_id, payload_hash, created_at) VALUES (?1,?2,?3,?4,?5)",
        params![rid, scope, problem_id, payload_hash, now],
    )?;
    Ok(false)
}

/// Cancel queued attempts and mark running attempts with `cancel_requested`.
/// Returns the running attempt ids that the caller should signal after commit.
fn cancel_queued_and_signal_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    retention: Option<usize>,
    now: &str,
    reason: &str,
) -> AppResult<Vec<String>> {
    let mut queued: Vec<(String, String, i64, i64)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT a.id, a.task_id, a.attempt_no, t.attempt_count FROM task_attempts a JOIN tasks t ON t.id=a.task_id
             WHERE a.problem_id=?1 AND a.status='queued'",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            queued.push(row?);
        }
    }
    for (attempt_id, task_id, attempt_no, _attempt_count) in queued {
        let current: Option<String> = tx
            .query_row(
                "SELECT current_attempt_id FROM tasks WHERE id=?1",
                params![task_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let is_current = current.as_deref() == Some(attempt_id.as_str());
        tx.execute(
            "UPDATE task_attempts SET status='cancelled', error=?1, finished_at=?2 WHERE id=?3",
            params![reason, now, attempt_id],
        )?;
        let report_id = format!("rep_cancel_{attempt_id}");
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM reports WHERE attempt_id=?1",
                params![attempt_id],
                |r| r.get(0),
            )
            .optional()?;
        let report_id = if let Some(existing) = existing {
            existing
        } else {
            let late = if is_current { 0i64 } else { 1i64 };
            let processed: Option<i64> = if late == 1 { Some(-1) } else { Some(0) };
            tx.execute(
                "INSERT INTO reports(id, problem_id, task_id, attempt_id, status, summary, error, late, processed_round, observer_processed, created_at)
                 VALUES (?1,?2,?3,?4,'cancelled',?5,NULL,?6,?7,1,?8)",
                params![report_id, problem_id, task_id, attempt_id, format!("任务已取消：{reason}"), late, processed, now],
            )?;
            tx.execute(
                "UPDATE task_attempts SET report_id=?1 WHERE id=?2",
                params![report_id, attempt_id],
            )?;
            report_id
        };
        let _ = report_id;
        if is_current {
            tx.execute(
                "UPDATE tasks SET status='cancelled', updated_at=?1 WHERE id=?2",
                params![now, task_id],
            )?;
        }
        crate::store::Store::append_event_tx(
            tx,
            problem_id,
            "task_cancelled",
            json!({
                "task_id": task_id,
                "attempt_id": attempt_id,
                "attempt_no": attempt_no,
                "reason": reason,
                "late": !is_current,
            }),
            retention,
            now,
        )?;
    }
    let running: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT id FROM task_attempts WHERE problem_id=?1 AND status='running' ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };
    for aid in &running {
        tx.execute(
            "UPDATE task_attempts SET cancel_requested=1 WHERE id=?1",
            params![aid],
        )?;
    }
    Ok(running)
}

fn message_hash(kind: &str, content: &str, force_redo: bool, grant_retry: bool) -> String {
    hash_json(&json!({
        "kind": kind,
        "content": content,
        "force_redo": force_redo,
        "grant_retry": grant_retry,
    }))
}

struct ReuseConclusion {
    id: String,
    content: String,
    facts_json: String,
    evidence_json: String,
}

fn find_reuse_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    digest: &str,
    content: &str,
) -> AppResult<Option<ReuseConclusion>> {
    let mut stmt = tx.prepare(
        "SELECT id, content, facts_json, evidence_json, request_text FROM conclusions
         WHERE problem_id=?1 AND context_digest=?2 AND request_text IS NOT NULL
         ORDER BY created_at DESC, rowid DESC LIMIT 30",
    )?;
    let rows = stmt.query_map(params![problem_id, digest], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    for row in rows {
        let (id, old_content, facts_json, evidence_json, old_request) = row?;
        if is_reworded_request(&old_request, content) {
            return Ok(Some(ReuseConclusion {
                id,
                content: old_content,
                facts_json,
                evidence_json,
            }));
        }
    }
    Ok(None)
}

impl AppState {
    pub async fn post_message(
        self: &Arc<Self>,
        problem_id: &str,
        req: MessageRequest,
    ) -> AppResult<ProblemState> {
        let content = validate_text_field("消息内容", &req.content, 8000, false)?;
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("msgreq"));
        if request_id.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_request_id",
                "request_id 过长（最多 200 字符）",
            ));
        }
        let hash = message_hash("followup", &content, req.force_redo, req.grant_retry);
        let retention = self.store.event_retention();
        let active_round = self.runtime.active_round(problem_id).is_some();
        let pid = problem_id.to_string();
        let rid = request_id.clone();
        let force_redo = req.force_redo;
        let grant_retry = req.grant_retry;
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                // Idempotency by request_id.
                if let Some((mid, mpid, mhash)) = tx
                    .query_row(
                        "SELECT id, problem_id, request_hash FROM messages WHERE request_id=?1",
                        params![rid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
                    )
                    .optional()?
                {
                    let _ = mid;
                    if mpid == pid && mhash.as_deref() == Some(hash.as_str()) {
                        return Ok(());
                    }
                    return Err(AppError::conflict(
                        "request_id_conflict",
                        "相同请求编号对应的消息内容不同",
                    ));
                }
                let Some(p) = load_problem_tx_state(tx, &pid)? else {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                };
                match p.status.as_str() {
                    "completed" | "ended" => {
                        return Err(AppError::conflict("problem_finished", "题目已结束，不能再发送消息"));
                    }
                    "stopping" => {
                        return Err(AppError::conflict("problem_stopping", "题目正在停止，请稍候刷新"));
                    }
                    "stopped" => {
                        return Err(AppError::conflict(
                            "problem_stopped",
                            "题目已停止，请先重新启动后再发送消息",
                        ));
                    }
                    _ => {}
                }

                // Repeated request with only wording changed: show the previous
                // conclusion without calling the model again (unless the user
                // explicitly asked to redo or retry).
                let budget_reached = budget_reached_now(
                    &serde_json::to_string(&p.budget).unwrap_or_else(|_| "{}".into()),
                    p.cost_spent_usd,
                );
                let pending_inputs: i64 = tx.query_row(
                    "SELECT (SELECT COUNT(*) FROM messages WHERE problem_id=?1 AND processed_round IS NULL) + (SELECT COUNT(*) FROM reports WHERE problem_id=?2 AND processed_round IS NULL AND late=0)",
                    params![pid, pid],
                    |r| r.get(0),
                )?;
                if !force_redo
                    && !grant_retry
                    && !active_round
                    && pending_inputs == 0
                    && matches!(p.status.as_str(), "running" | "waiting_user")
                {
                    let digest = context_digest_tx(tx, &pid)?;
                    if let Some(prev) = find_reuse_tx(tx, &pid, &digest, &content)? {
                        let message_id = new_id("msg");
                        let new_cid = new_id("con");
                        tx.execute(
                            "INSERT INTO conclusions(id, problem_id, run_id, round_no, content, facts_json, evidence_json, reused_from, request_text, context_digest, created_at)
                             VALUES (?1,?2,NULL,NULL,?3,?4,?5,?6,?7,?8,?9)",
                            params![
                                new_cid,
                                pid,
                                prev.content,
                                prev.facts_json,
                                prev.evidence_json,
                                prev.id,
                                content,
                                digest,
                                now
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO messages(id, problem_id, request_id, request_hash, role, kind, content, force_redo, grant_retry, processed_round, reused_conclusion_id, created_at)
                             VALUES (?1,?2,?3,?4,'user','followup',?5,0,0,0,?6,?7)",
                            params![message_id, pid, rid, hash, content, new_cid, now],
                        )?;
                        tx.execute(
                            "UPDATE problems SET model_retry_count=0, updated_at=?1 WHERE id=?2",
                            params![now, pid],
                        )?;
                        crate::store::Store::append_event_tx(
                            tx,
                            &pid,
                            "conclusion_added",
                            json!({
                                "conclusion_id": new_cid,
                                "reused": true,
                                "reused_from": prev.id,
                                "message_id": message_id,
                                "content_preview": truncate_chars(&prev.content, 200),
                            }),
                            retention,
                            &now,
                        )?;
                        crate::store::Store::append_event_tx(
                            tx,
                            &pid,
                            "message_added",
                            json!({"message_id": message_id, "kind": "followup", "reused": true}),
                            retention,
                            &now,
                        )?;
                        return Ok(());
                    }
                }

                let message_id = new_id("msg");
                tx.execute(
                    "INSERT INTO messages(id, problem_id, request_id, request_hash, role, kind, content, force_redo, grant_retry, processed_round, created_at)
                     VALUES (?1,?2,?3,?4,'user','followup',?5,?6,?7,NULL,?8)",
                    params![message_id, pid, rid, hash, content, if force_redo { 1 } else { 0 }, if grant_retry { 1 } else { 0 }, now],
                )?;
                let transition = p.status == "waiting_user" && !budget_reached;
                let new_status = if transition { "running" } else { p.status.as_str() };
                let new_version = if transition { p.control_version + 1 } else { p.control_version };
                let new_retry = if force_redo || p.retry_granted { 1 } else { 0 };
                tx.execute(
                    "UPDATE problems SET input_revision=input_revision+1, retry_granted=?1, status=?2, control_version=?3, waiting_json=CASE WHEN ?2='running' THEN NULL ELSE waiting_json END, model_retry_count=0, updated_at=?4 WHERE id=?5",
                    params![new_retry, new_status, new_version, now, pid],
                )?;
                crate::store::Store::append_event_tx(
                    tx,
                    &pid,
                    "message_added",
                    json!({
                        "message_id": message_id,
                        "kind": "followup",
                        "force_redo": force_redo,
                        "grant_retry": grant_retry,
                    }),
                    retention,
                    &now,
                )?;
                if transition {
                    let change_set_id = new_id("chs");
                    let mut status_change = crate::store::StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:waiting_user@v{}", p.control_version));
                    status_change.after_ref = Some(format!("status:running@v{new_version}"));
                    status_change.reason_code = Some("auto_resume_message".to_string());
                    status_change.request_id = Some(rid.clone());
                    status_change.change_set_id = Some(change_set_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                    if let Some(reason) = &p.waiting {
                        crate::store::resolve_open_blockers_for_reason_tx(
                            tx,
                            &pid,
                            reason.code.as_str(),
                            "user",
                            "local",
                            "engine",
                            "auto_resume_message",
                            "新消息到达并恢复运行，清除对应等待条件",
                            Some(&rid),
                            Some(&change_set_id),
                            &now,
                        )?;
                    }
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "control_changed",
                        json!({"action": "auto_resume_message", "status": "running", "control_version": new_version}),
                        retention,
                        &now,
                    )?;
                }
                Ok(())
            })
            .await?;
        self.load_state(problem_id).await
    }

    pub async fn update_target(
        self: &Arc<Self>,
        problem_id: &str,
        req: TargetUpdateRequest,
    ) -> AppResult<ProblemState> {
        let target = validate_text_field("目标", &req.target, 20_000, false)?;
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("tgt"));
        if request_id.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_request_id",
                "request_id 过长（最多 200 字符）",
            ));
        }
        let hash = crate::util::hash_json(&json!({
            "kind": "target_update",
            "target": target,
            "force_redo": req.force_redo,
            "expected_project_revision": req.expected_project_revision,
        }));
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let rid = request_id.clone();
        let force_redo = req.force_redo;
        let expected_project_revision = req.expected_project_revision;
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if let Some((_mid, mpid, mhash)) = tx
                    .query_row(
                        "SELECT id, problem_id, request_hash FROM messages WHERE request_id=?1",
                        params![rid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
                    )
                    .optional()?
                {
                    if mpid == pid && mhash.as_deref() == Some(hash.as_str()) {
                        return Ok(());
                    }
                    return Err(AppError::conflict(
                        "request_id_conflict",
                        "相同请求编号对应的目标更新内容不同",
                    ));
                }
                let Some(p) = load_problem_tx_state(tx, &pid)? else {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                };
                let Some(expected_revision) = expected_project_revision else {
                    return Err(AppError::precondition_required(
                        "precondition_required",
                        "修改工程定义必须提供 expected_project_revision，请刷新页面后再操作",
                    )
                    .with_details(json!({"project_revision": p.target_revision})));
                };
                if expected_revision != p.target_revision {
                    return Err(AppError::conflict(
                        "stale_project_revision",
                        "工程定义已被他人修改，请刷新后再操作",
                    )
                    .with_details(json!({"project_revision": p.target_revision})));
                }
                match p.status.as_str() {
                    "completed" | "ended" => {
                        return Err(AppError::conflict("problem_finished", "题目已结束，不能更正目标"));
                    }
                    "stopping" => {
                        return Err(AppError::conflict("problem_stopping", "题目正在停止，请稍候刷新"));
                    }
                    _ => {}
                }
                let budget_json = serde_json::to_string(&p.budget).unwrap_or_else(|_| "{}".into());
                let budget_reached = budget_reached_now(&budget_json, p.cost_spent_usd);
                let change_set_id = new_id("chs");
                let message_id = new_id("msg");
                tx.execute(
                    "INSERT INTO messages(id, problem_id, request_id, request_hash, role, kind, content, force_redo, grant_retry, processed_round, created_at)
                     VALUES (?1,?2,?3,?4,'user','target_update',?5,?6,0,NULL,?7)",
                    params![message_id, pid, rid, hash, target, if force_redo { 1 } else { 0 }, now],
                )?;
                let transition = p.status == "waiting_user" && !budget_reached;
                let new_status = if transition { "running" } else { p.status.as_str() };
                let new_version = if transition { p.control_version + 1 } else { p.control_version };
                let new_retry = if force_redo || p.retry_granted { 1 } else { 0 };
                tx.execute(
                    "UPDATE problems SET target=?1, target_revision=target_revision+1, input_revision=input_revision+1, retry_granted=?2, status=?3, control_version=?4, waiting_json=CASE WHEN ?3='running' THEN NULL ELSE waiting_json END, model_retry_count=0, updated_at=?5 WHERE id=?6",
                    params![target, new_retry, new_status, new_version, now, pid],
                )?;
                let new_target_rev: i64 = tx.query_row(
                    "SELECT target_revision FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )?;
                let current_title: String = tx.query_row(
                    "SELECT title FROM problems WHERE id=?1",
                    params![pid],
                    |r| r.get(0),
                )?;
                crate::store::insert_project_revision_tx(
                    tx,
                    &pid,
                    new_target_rev,
                    &current_title,
                    &target,
                    Some(new_target_rev - 1),
                    "user",
                    "local",
                    Some("target updated by user"),
                    &now,
                )?;
                let mut project_change = crate::store::StateChangeInput::new(
                    "user",
                    "local",
                    "engine",
                    "project",
                    &pid,
                    "project_revision_updated",
                );
                project_change.before_ref = Some(format!("project:{pid}@r{}", new_target_rev - 1));
                project_change.after_ref = Some(format!("project:{pid}@r{new_target_rev}"));
                project_change.reason_code = Some("target_update".to_string());
                project_change.reason = Some("用户更正题目目标".to_string());
                project_change.request_id = Some(rid.clone());
                project_change.change_set_id = Some(change_set_id.clone());
                crate::store::record_state_change_tx(tx, &pid, &project_change, &now)?;
                if transition {
                    if let Some(reason) = &p.waiting {
                        crate::store::resolve_open_blockers_for_reason_tx(
                            tx,
                            &pid,
                            reason.code.as_str(),
                            "user",
                            "local",
                            "engine",
                            "target_updated",
                            "目标更正后清除对应的旧等待条件",
                            Some(&rid),
                            Some(&change_set_id),
                            &now,
                        )?;
                    }
                    let mut status_change = crate::store::StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:{}@v{}", p.status, p.control_version));
                    status_change.after_ref = Some(format!("status:{new_status}@v{new_version}"));
                    status_change.reason_code = Some("auto_resume_target".to_string());
                    status_change.request_id = Some(rid.clone());
                    status_change.change_set_id = Some(change_set_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                }
                // Target revision changed: rebuild immediately so facts from
                // the old project definition cannot be read even before the
                // next model round commits.
                crate::store::rebuild_state_projection_tx(tx, &pid, &now)?;
                crate::store::Store::append_event_tx(
                    tx,
                    &pid,
                    "target_updated",
                    json!({
                        "target_revision": new_target_rev,
                        "message_id": message_id,
                        "force_redo": force_redo,
                        "status": new_status,
                    }),
                    retention,
                    &now,
                )?;
                if transition {
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "control_changed",
                        json!({"action": "auto_resume_target", "status": "running", "control_version": new_version}),
                        retention,
                        &now,
                    )?;
                }
                Ok(())
            })
            .await?;
        self.load_state(problem_id).await
    }

    pub async fn control(
        self: &Arc<Self>,
        problem_id: &str,
        req: ControlRequest,
    ) -> AppResult<ProblemState> {
        let action = req.action.trim().to_ascii_lowercase();
        if !matches!(
            action.as_str(),
            "pause" | "resume" | "stop" | "restart" | "retry" | "finish"
        ) {
            return Err(AppError::bad_request(
                "invalid_action",
                "action 必须是 pause、resume、stop、restart、retry 或 finish",
            ));
        }
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("ctl"));
        let payload_hash = hash_json(&json!({
            "action": action,
            "expected_control_version": req.expected_control_version,
            "budget_adjustment": req.budget_adjustment,
            "solved": req.solved,
            "note": req.note,
            "evidence": req.evidence,
            "candidate_ids": req.candidate_ids,
        }));
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let rid = request_id.clone();
        let req2 = req.clone();
        let action2 = action.clone();
        let outcome = self
            .store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if record_idempotency_tx(tx, Some(&rid), "control", &pid, &payload_hash, &now)? {
                    return Ok(ControlTxOutcome {
                        replay: true,
                        cancel_attempts: Vec::new(),
                        detach_round: false,
                    });
                }
                let Some(p) = load_problem_tx_state(tx, &pid)? else {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                };
                if let Some(expected) = req2.expected_control_version {
                    if expected != p.control_version {
                        return Err(stale_control_error(p.control_version, &p.status));
                    }
                }
                let mut cancel_attempts = Vec::new();
                let mut detach_round = false;
                let original_status = p.status.clone();
                let original_version = p.control_version;
                let change_set_id = new_id("chs");
                let waiting_code_before = p.waiting.as_ref().map(|w| w.code);
                let paused_blocker_code_before = if p.status == "paused" {
                    crate::store::latest_open_blocker_info_conn(tx, &pid)?
                        .map(|(code, _)| WaitingCode::parse(&code))
                } else {
                    None
                };
                match action2.as_str() {
                    "pause" => {
                        if matches!(p.status.as_str(), "running" | "waiting_user") {
                            let new_version = p.control_version + 1;
                            tx.execute(
                                "UPDATE problems SET status='paused', waiting_json=NULL, control_version=?1, updated_at=?2 WHERE id=?3 AND status IN ('running','waiting_user')",
                                params![new_version, now, pid],
                            )?;
                            crate::store::Store::append_event_tx(
                                tx,
                                &pid,
                                "control_changed",
                                json!({"action": "pause", "status": "paused", "control_version": new_version}),
                                retention,
                                &now,
                            )?;
                        } else if p.status != "paused" {
                            return Err(AppError::conflict(
                                "invalid_state",
                                format!("当前状态 {} 不能暂停", p.status),
                            ));
                        }
                    }
                    "resume" => {
                        // Continuing a problem that still has a user-facing
                        // waiting condition keeps waiting_user; it does not
                        // grant retry or close the condition.
                        if p.status == "waiting_user"
                            && matches!(
                                p.waiting.as_ref().map(|w| w.code),
                                Some(
                                    WaitingCode::AwaitingUser
                                        | WaitingCode::MissingMaterial
                                        | WaitingCode::NeedClarification
                                )
                            )
                        {
                            return Ok(ControlTxOutcome {
                                replay: false,
                                cancel_attempts,
                                detach_round,
                            });
                        }
                        match p.status.as_str() {
                            "running" => {}
                            "paused" | "waiting_user" => {
                                let new_budget = apply_budget_adjustment_parts(
                                    &p.budget,
                                    p.cost_spent_usd,
                                    p.waiting.as_ref(),
                                    req2.budget_adjustment.as_ref(),
                                    &now,
                                )?;
                                let new_version = p.control_version + 1;
                                let budget_json = new_budget
                                    .as_ref()
                                    .map(|b| serde_json::to_string(b).unwrap_or_else(|_| "{}".into()));
                                // Pausing a waiting problem hides its current
                                // waiting reason but keeps the underlying
                                // blocker open. Continuing such a paused
                                // problem restores waiting_user with the
                                // original condition instead of silently
                                // granting a retry.
                                let pending_input: i64 = tx.query_row(
                                    "SELECT (SELECT COUNT(*) FROM messages WHERE problem_id=?1 AND processed_round IS NULL) + (SELECT COUNT(*) FROM reports WHERE problem_id=?1 AND processed_round IS NULL AND late=0)",
                                    params![pid],
                                    |r| r.get(0),
                                )?;
                                if p.status == "paused" && pending_input == 0 {
                                    if let Some((code, message)) =
                                        crate::store::latest_open_blocker_info_conn(tx, &pid)?
                                    {
                                        let restored = WaitingReason::new(
                                            WaitingCode::parse(&code),
                                            message.clone(),
                                        );
                                        let waiting_json = serde_json::to_string(&restored)
                                            .unwrap_or_else(|_| "{}".into());
                                        tx.execute(
                                            "UPDATE problems SET status='waiting_user', waiting_json=?1, control_version=?2, model_retry_count=0, budget_json=COALESCE(?3, budget_json), updated_at=?4 WHERE id=?5",
                                            params![waiting_json, new_version, budget_json, now, pid],
                                        )?;
                                        let mut status_change =
                                            crate::store::StateChangeInput::new(
                                                "user",
                                                "local",
                                                "engine",
                                                "problem",
                                                &pid,
                                                "status_changed",
                                            );
                                        status_change.before_ref = Some(format!(
                                            "status:paused@v{}",
                                            p.control_version
                                        ));
                                        status_change.after_ref = Some(format!(
                                            "status:waiting_user@v{new_version}"
                                        ));
                                        status_change.reason_code =
                                            Some("resume_waiting".to_string());
                                        status_change.reason = Some(message);
                                        status_change.request_id = Some(rid.clone());
                                        status_change.change_set_id =
                                            Some(change_set_id.clone());
                                        crate::store::record_state_change_tx(
                                            tx,
                                            &pid,
                                            &status_change,
                                            &now,
                                        )?;
                                        crate::store::Store::append_event_tx(
                                            tx,
                                            &pid,
                                            "control_changed",
                                            json!({
                                                "action": "resume_waiting",
                                                "status": "waiting_user",
                                                "control_version": new_version,
                                                "waiting_reason": restored,
                                                "budget_adjusted": new_budget.is_some(),
                                            }),
                                            retention,
                                            &now,
                                        )?;
                                        return Ok(ControlTxOutcome {
                                            replay: false,
                                            cancel_attempts,
                                            detach_round,
                                        });
                                    }
                                }
                                let from_waiting = p.status == "waiting_user";
                                let new_status = "running";
                                let new_epoch = p.control_epoch;
                                let new_input = if from_waiting {
                                    p.input_revision + 1
                                } else {
                                    p.input_revision
                                };
                                let new_retry = if from_waiting || p.retry_granted { 1 } else { 0 };
                                tx.execute(
                                    "UPDATE problems SET status=?1, control_version=?2, control_epoch=?3, input_revision=?4, retry_granted=?5, waiting_json=NULL, model_retry_count=0, budget_json=COALESCE(?6, budget_json), updated_at=?7 WHERE id=?8",
                                    params![new_status, new_version, new_epoch, new_input, new_retry, budget_json, now, pid],
                                )?;
                                crate::store::Store::append_event_tx(
                                    tx,
                                    &pid,
                                    "control_changed",
                                    json!({
                                        "action": if from_waiting { "retry_resume" } else { "resume" },
                                        "status": "running",
                                        "control_version": new_version,
                                        "budget_adjusted": new_budget.is_some(),
                                    }),
                                    retention,
                                    &now,
                                )?;
                            }
                            "stopped" => {
                                return Err(AppError::conflict(
                                    "invalid_state",
                                    "题目已停止，请使用重新启动（restart）",
                                ));
                            }
                            _ => {
                                return Err(AppError::conflict(
                                    "invalid_state",
                                    format!("当前状态 {} 不能继续", p.status),
                                ));
                            }
                        }
                    }
                    "retry" => {
                        if p.status != "waiting_user" {
                            return Err(AppError::conflict(
                                "invalid_state",
                                format!("当前状态 {} 不能明确重试（等待补充时可用）", p.status),
                            ));
                        }
                        let new_budget = apply_budget_adjustment_parts(
                            &p.budget,
                            p.cost_spent_usd,
                            p.waiting.as_ref(),
                            req2.budget_adjustment.as_ref(),
                            &now,
                        )?;
                        let new_version = p.control_version + 1;
                        let budget_json = new_budget
                            .as_ref()
                            .map(|b| serde_json::to_string(b).unwrap_or_else(|_| "{}".into()));
                        tx.execute(
                            "UPDATE problems SET status='running', control_version=?1, input_revision=input_revision+1, retry_granted=1, waiting_json=NULL, model_retry_count=0, budget_json=COALESCE(?2, budget_json), updated_at=?3 WHERE id=?4",
                            params![new_version, budget_json, now, pid],
                        )?;
                        crate::store::Store::append_event_tx(
                            tx,
                            &pid,
                            "control_changed",
                            json!({"action": "retry", "status": "running", "control_version": new_version, "budget_adjusted": new_budget.is_some()}),
                            retention,
                            &now,
                        )?;
                    }
                    "restart" => {
                        if p.status != "stopped" {
                            return Err(AppError::conflict(
                                "invalid_state",
                                format!("当前状态 {} 不能重新启动（仅 stopped 可用）", p.status),
                            ));
                        }
                        let new_budget = apply_budget_adjustment_parts(
                            &p.budget,
                            p.cost_spent_usd,
                            p.waiting.as_ref(),
                            req2.budget_adjustment.as_ref(),
                            &now,
                        )?;
                        let new_version = p.control_version + 1;
                        let new_epoch = p.control_epoch + 1;
                        let budget_json = new_budget
                            .as_ref()
                            .map(|b| serde_json::to_string(b).unwrap_or_else(|_| "{}".into()));
                        tx.execute(
                            "UPDATE problems SET status='running', control_version=?1, control_epoch=?2, input_revision=input_revision+1, retry_granted=1, waiting_json=NULL, model_retry_count=0, outcome=NULL, completion_json=NULL, budget_json=COALESCE(?3, budget_json), updated_at=?4 WHERE id=?5",
                            params![new_version, new_epoch, budget_json, now, pid],
                        )?;
                        crate::store::Store::append_event_tx(
                            tx,
                            &pid,
                            "control_changed",
                            json!({"action": "restart", "status": "running", "control_version": new_version, "budget_adjusted": new_budget.is_some()}),
                            retention,
                            &now,
                        )?;
                    }
                    "stop" => {
                        if matches!(p.status.as_str(), "stopping" | "stopped") {
                            // Idempotent no-op for a fresh request id.
                        } else if matches!(p.status.as_str(), "completed" | "ended") {
                            return Err(AppError::conflict("invalid_state", "题目已结束，无需停止"));
                        } else {
                            cancel_attempts = cancel_queued_and_signal_tx(
                                tx,
                                &pid,
                                retention,
                                &now,
                                "用户停止题目",
                            )?;
                            let new_status = if cancel_attempts.is_empty() { "stopped" } else { "stopping" };
                            let new_version = p.control_version + 1;
                            let new_epoch = p.control_epoch + 1;
                            tx.execute(
                                "UPDATE problems SET status=?1, control_version=?2, control_epoch=?3, waiting_json=NULL, retry_granted=0, updated_at=?4 WHERE id=?5",
                                params![new_status, new_version, new_epoch, now, pid],
                            )?;
                            crate::store::Store::append_event_tx(
                                tx,
                                &pid,
                                "control_changed",
                                json!({"action": "stop", "status": new_status, "control_version": new_version}),
                                retention,
                                &now,
                            )?;
                            detach_round = true;
                        }
                    }
                    "finish" => {
                        if matches!(p.status.as_str(), "completed" | "ended") {
                            // Already finished; return current state.
                        } else {
                            let solved = req2.solved.unwrap_or(false);
                            let mut requested: Vec<String> = Vec::new();
                            for cid in &req2.candidate_ids {
                                let cid = cid.trim();
                                if !cid.is_empty() && !requested.iter().any(|x| x == cid) {
                                    requested.push(cid.to_string());
                                }
                            }
                            for cid in &requested {
                                let exists: Option<String> = tx
                                    .query_row(
                                        "SELECT id FROM candidates WHERE id=?1 AND problem_id=?2",
                                        params![cid, pid],
                                        |r| r.get(0),
                                    )
                                    .optional()?;
                                if exists.is_none() {
                                    return Err(AppError::bad_request(
                                        "candidate_not_found",
                                        format!("候选 {cid} 不属于该题目"),
                                    ));
                                }
                            }
                            let mut candidate_ids = requested.clone();
                            if solved {
                                let mut stmt = tx.prepare(
                                    "SELECT id FROM candidates WHERE problem_id=?1 AND status='confirmed' ORDER BY id",
                                )?;
                                let rows = stmt.query_map(params![pid], |r| r.get::<_, String>(0))?;
                                for row in rows {
                                    let id = row?;
                                    if !candidate_ids.contains(&id) {
                                        candidate_ids.push(id);
                                    }
                                }
                            }
                            let note = req2.note.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
                            let evidence_text = req2.evidence.as_deref().map(|s| s.trim().to_string()).unwrap_or_default();
                            let mut evidence: Vec<String> = Vec::new();
                            if !evidence_text.is_empty() {
                                evidence.push(evidence_text);
                            }
                            for cid in &candidate_ids {
                                evidence.push(format!("candidate:{cid}"));
                            }
                            if solved && evidence.is_empty() && candidate_ids.is_empty() {
                                return Err(AppError::bad_request(
                                    "evidence_required",
                                    "确认本题已解决时必须保留依据：请填写依据说明或勾选/提供候选结果",
                                ));
                            }
                            let outcome = if solved { Outcome::Solved } else { Outcome::Ended };
                            let completion = CompletionView {
                                outcome,
                                note: note.clone(),
                                evidence,
                                candidate_ids,
                                finished_at: now.clone(),
                            };
                            cancel_attempts = cancel_queued_and_signal_tx(
                                tx,
                                &pid,
                                retention,
                                &now,
                                if solved { "用户确认已解决并结束本题" } else { "用户结束本题" },
                            )?;
                            let new_status = if solved { "completed" } else { "ended" };
                            let new_version = p.control_version + 1;
                            let new_epoch = p.control_epoch + 1;
                            let completion_json = serde_json::to_string(&completion).unwrap_or_else(|_| "{}".into());
                            tx.execute(
                                "UPDATE problems SET status=?1, outcome=?2, completion_json=?3, control_version=?4, control_epoch=?5, waiting_json=NULL, retry_granted=0, updated_at=?6 WHERE id=?7",
                                params![new_status, outcome.as_str(), completion_json, new_version, new_epoch, now, pid],
                            )?;
                            crate::store::Store::append_event_tx(
                                tx,
                                &pid,
                                "problem_finished",
                                json!({
                                    "status": new_status,
                                    "outcome": outcome.as_str(),
                                    "control_version": new_version,
                                    "candidate_ids": completion.candidate_ids,
                                    "note": truncate_chars(&note, 300),
                                }),
                                retention,
                                &now,
                            )?;
                            detach_round = true;
                        }
                    }
                    _ => unreachable!(),
                }
                let (after_status, after_version): (String, i64) = tx.query_row(
                    "SELECT status, control_version FROM problems WHERE id=?1",
                    params![pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if after_status != original_status || after_version != original_version {
                    let mut status_change = crate::store::StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:{original_status}@v{original_version}"));
                    status_change.after_ref =
                        Some(format!("status:{after_status}@v{after_version}"));
                    status_change.reason_code = Some(action2.clone());
                    status_change.reason = req2
                        .note
                        .as_deref()
                        .map(|s| truncate_chars(s.trim(), 300))
                        .filter(|s| !s.is_empty());
                    status_change.request_id = Some(rid.clone());
                    status_change.change_set_id = Some(change_set_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                }
                if after_status != "waiting_user" {
                    match action2.as_str() {
                        "stop" | "finish" | "restart" => {
                            crate::store::resolve_open_blockers_tx(
                                tx,
                                &pid,
                                "user",
                                "local",
                                "engine",
                                &action2,
                                &format!("控制动作 {action2} 清除了当前等待条件"),
                                Some(&rid),
                                Some(&change_set_id),
                                &now,
                            )?;
                        }
                        "resume" => {
                            let code = waiting_code_before.or(paused_blocker_code_before);
                            if let Some(code) = code {
                                crate::store::resolve_open_blockers_for_reason_tx(
                                    tx,
                                    &pid,
                                    code.as_str(),
                                    "user",
                                    "local",
                                    "engine",
                                    "resume",
                                    "继续运行后清除对应的等待条件",
                                    Some(&rid),
                                    Some(&change_set_id),
                                    &now,
                                )?;
                            }
                        }
                        // Explicit retry grants one retry attempt; it does not
                        // resolve missing-material or clarification conditions.
                        "retry" => {}
                        _ => {}
                    }
                }
                Ok(ControlTxOutcome {
                    replay: false,
                    cancel_attempts,
                    detach_round,
                })
            })
            .await?;

        let was_restart = action == "restart" && !outcome.replay;
        if !outcome.replay {
            // Any control change (pause/stop/retry/resume/finish) ends a
            // pending report batch wait immediately and makes the next
            // coordinator tick skip batching for this problem.
            self.runtime.clear_batch_wait(problem_id);
            self.runtime.request_batch_bypass(problem_id);
            if outcome.detach_round {
                self.runtime.detach_round(problem_id);
            }
            if !outcome.cancel_attempts.is_empty() {
                self.runtime.cancel_attempts(&outcome.cancel_attempts);
            }
            self.store.notify();
        }
        if was_restart {
            // Materials uploaded while stopped may satisfy waiting tasks.
            self.apply_material_effects(problem_id, 0).await?;
        }
        self.load_state(problem_id).await
    }

    pub async fn decide_candidate(
        self: &Arc<Self>,
        problem_id: &str,
        candidate_id: &str,
        req: CandidateDecisionRequest,
    ) -> AppResult<ProblemState> {
        let action = req.action.trim().to_ascii_lowercase();
        if !matches!(action.as_str(), "confirm" | "exclude") {
            return Err(AppError::bad_request(
                "invalid_action",
                "候选操作只能是 confirm 或 exclude",
            ));
        }
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("candreq"));
        let payload_hash = hash_json(&json!({
            "candidate_id": candidate_id,
            "action": action,
            "note": req.note,
            "expected_status": req.expected_status,
        }));
        let scope = "candidate_decision";
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let cid = candidate_id.to_string();
        let action2 = action.clone();
        let note = req
            .note
            .as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let expected_status = req
            .expected_status
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if record_idempotency_tx(tx, Some(&request_id), scope, &pid, &payload_hash, &now)? {
                    return Ok(());
                }
                let problem_exists: Option<String> = tx
                    .query_row("SELECT id FROM problems WHERE id=?1", params![pid], |r| r.get(0))
                    .optional()?;
                if problem_exists.is_none() {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                }
                let row: Option<(String, String)> = tx
                    .query_row(
                        "SELECT status, material_versions_json FROM candidates WHERE id=?1 AND problem_id=?2",
                        params![cid, pid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((old_status, versions_json)) = row else {
                    return Err(AppError::not_found("candidate_not_found", "候选不存在"));
                };
                if let Some(expected) = &expected_status {
                    if expected != &old_status {
                        return Err(AppError::conflict(
                            "stale_candidate_decision",
                            "候选状态已变化，请刷新后再操作",
                        )
                        .with_details(json!({
                            "candidate_id": cid,
                            "status": old_status,
                        })));
                    }
                }
                let new_status = if action2 == "confirm" { "confirmed" } else { "excluded" };
                if old_status == new_status {
                    return Ok(());
                }
                tx.execute(
                    "UPDATE candidates SET status=?1, decided_at=?2, decision_note=?3, updated_at=?2 WHERE id=?4",
                    params![new_status, now, note, cid],
                )?;
                let mut candidate_change = crate::store::StateChangeInput::new(
                    "user",
                    "local",
                    "engine",
                    "candidate",
                    &cid,
                    "candidate_decided",
                );
                candidate_change.before_ref = Some(format!("candidate:{cid}@{old_status}"));
                candidate_change.after_ref = Some(format!("candidate:{cid}@{new_status}"));
                candidate_change.reason_code = Some(action2.clone());
                candidate_change.reason = note.clone();
                candidate_change.request_id = Some(request_id.clone());
                crate::store::record_state_change_tx(tx, &pid, &candidate_change, &now)?;
                let event_kind = if new_status == "confirmed" {
                    "candidate_confirmed"
                } else {
                    "candidate_excluded"
                };
                let versions: Vec<String> = serde_json::from_str(&versions_json).unwrap_or_default();
                crate::store::Store::append_event_tx(
                    tx,
                    &pid,
                    event_kind,
                    json!({
                        "candidate_id": cid,
                        "status": new_status,
                        "material_versions": versions,
                        "note": note,
                    }),
                    retention,
                    &now,
                )?;
                Ok(())
            })
            .await?;
        self.load_state(problem_id).await
    }

    /// Human verification / dispute / refutation of one knowledge revision.
    /// Appends a new immutable revision; model actors cannot override it later.
    pub async fn verify_knowledge(
        self: &Arc<Self>,
        problem_id: &str,
        knowledge_id: &str,
        req: KnowledgeVerificationRequest,
    ) -> AppResult<ProblemState> {
        let action = req.action.trim().to_ascii_lowercase();
        let verification = match action.as_str() {
            "verify" => "verified",
            "dispute" => "disputed",
            "refute" => "refuted",
            _ => {
                return Err(AppError::bad_request(
                    "invalid_action",
                    "action 必须是 verify、dispute 或 refute",
                ));
            }
        };
        let reason = req.reason.trim().to_string();
        if reason.is_empty() {
            return Err(AppError::bad_request(
                "reason_required",
                "核验、争议或证伪必须填写理由",
            ));
        }
        if reason.chars().count() > 2000 {
            return Err(AppError::bad_request(
                "reason_too_long",
                "理由不能超过 2000 个字符",
            ));
        }
        if req.evidence_refs.len() > 16 {
            return Err(AppError::bad_request(
                "too_many_evidence_refs",
                "证据引用最多 16 项",
            ));
        }
        let request_id = req
            .request_id
            .clone()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| new_id("knv"));
        if request_id.chars().count() > 200 {
            return Err(AppError::bad_request(
                "invalid_request_id",
                "request_id 过长（最多 200 字符）",
            ));
        }
        let payload_hash = hash_json(&json!({
            "knowledge_id": knowledge_id,
            "action": action,
            "reason": reason,
            "evidence_refs": req.evidence_refs,
            "expected_revision": req.expected_revision,
        }));
        let pid = problem_id.to_string();
        let kid = knowledge_id.to_string();
        let rid = request_id.clone();
        let verification_owned = verification.to_string();
        let refs = req.evidence_refs;
        let expected = req.expected_revision;
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if record_idempotency_tx(
                    tx,
                    Some(&rid),
                    "knowledge_verification",
                    &pid,
                    &payload_hash,
                    &now,
                )? {
                    return Ok(());
                }
                let exists: Option<String> = tx
                    .query_row("SELECT id FROM problems WHERE id=?1", params![pid], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if exists.is_none() {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                }
                let actor = crate::store::KnowledgeActor {
                    actor_type: "user",
                    actor_id: "local",
                    component: "engine",
                    round: None,
                    run_id: None,
                    request_id: Some(&rid),
                    reason: Some(&reason),
                    strict_evidence: true,
                    change_set_id: None,
                };
                crate::store::verify_knowledge_tx(
                    tx,
                    &pid,
                    &kid,
                    &verification_owned,
                    &reason,
                    &refs,
                    expected,
                    &actor,
                    &now,
                )?;
                Ok(())
            })
            .await?;
        self.load_state(problem_id).await
    }
}

struct ControlTxOutcome {
    replay: bool,
    cancel_attempts: Vec<String>,
    detach_round: bool,
}

fn resolve_versions_for_requirements_tx(
    tx: &Transaction<'_>,
    problem_id: &str,
    kind: TaskKind,
    requirements: &[MaterialRequirement],
) -> AppResult<Vec<String>> {
    let mut mats: Vec<(String, String, String, i64)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, filename, sha256, version_no FROM materials WHERE problem_id=?1 ORDER BY version_no DESC, id ASC",
        )?;
        let rows = stmt.query_map(params![problem_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            mats.push(row?);
        }
    }
    let mut versions: Vec<String> = Vec::new();
    if !requirements.is_empty() {
        for req in requirements {
            if let Some(m) = mats
                .iter()
                .filter(|(_, filename, sha, _)| {
                    filename == &req.name
                        && req
                            .sha256
                            .as_deref()
                            .map(|want| sha == want)
                            .unwrap_or(true)
                })
                .max_by_key(|(_, _, _, ver)| *ver)
            {
                versions.push(m.0.clone());
            }
        }
    } else if kind.uses_materials() {
        let mut seen = HashSet::new();
        for (id, filename, _, _) in &mats {
            if seen.insert(filename.clone()) {
                versions.push(id.clone());
            }
        }
    }
    versions.sort();
    versions.dedup();
    Ok(versions)
}

impl AppState {
    pub async fn retry_task(
        self: &Arc<Self>,
        problem_id: &str,
        task_id: &str,
        req: RetryTaskRequest,
    ) -> AppResult<ProblemState> {
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("tretry"));
        let payload_hash = hash_json(&json!({
            "task_id": task_id,
            "expected_control_version": req.expected_control_version,
        }));
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let tid = task_id.to_string();
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if record_idempotency_tx(tx, Some(&request_id), "task_retry", &pid, &payload_hash, &now)? {
                    return Ok(());
                }
                let Some(p) = load_problem_tx_state(tx, &pid)? else {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                };
                if let Some(expected) = req.expected_control_version {
                    if expected != p.control_version {
                        return Err(stale_control_error(p.control_version, &p.status));
                    }
                }
                match p.status.as_str() {
                    "stopping" => {
                        return Err(AppError::conflict("problem_stopping", "题目正在停止，请稍候刷新"));
                    }
                    "stopped" => {
                        return Err(AppError::conflict("problem_stopped", "题目已停止，请先重新启动"));
                    }
                    "completed" | "ended" => {
                        return Err(AppError::conflict("problem_finished", "题目已结束，不能重试任务"));
                    }
                    _ => {}
                }
                let row: Option<(String, Option<String>, i64, String)> = tx
                    .query_row(
                        "SELECT status, current_attempt_id, attempt_count, kind FROM tasks WHERE id=?1 AND problem_id=?2",
                        params![tid, pid],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, Option<String>>(1)?,
                                r.get::<_, i64>(2)?,
                                r.get::<_, String>(3)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((task_status, current_attempt, attempt_count, kind_s)) = row else {
                    return Err(AppError::not_found("task_not_found", "任务不存在"));
                };
                if matches!(task_status.as_str(), "queued" | "running") {
                    return Err(AppError::conflict(
                        "task_active",
                        "任务仍在排队或运行，不能重复重试",
                    ));
                }
                if let Some(aid) = &current_attempt {
                    let astatus: Option<String> = tx
                        .query_row(
                            "SELECT status FROM task_attempts WHERE id=?1",
                            params![aid],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if matches!(astatus.as_deref(), Some("queued") | Some("running")) {
                        return Err(AppError::conflict(
                            "task_active",
                            "任务仍有运行中的尝试，请先等待其结束",
                        ));
                    }
                }
                let budget_json = serde_json::to_string(&p.budget).unwrap_or_else(|_| "{}".into());
                if budget_reached_now(&budget_json, p.cost_spent_usd) {
                    return Err(budget_limit_error_parts(&p.budget, p.cost_spent_usd, p.waiting.as_ref()));
                }
                let reqs_json: String = tx.query_row(
                    "SELECT requirements_json FROM tasks WHERE id=?1",
                    params![tid],
                    |r| r.get(0),
                )?;
                let requirements: Vec<MaterialRequirement> = serde_json::from_str(&reqs_json).unwrap_or_default();
                let kind = crate::store::parse_task_kind(&kind_s).unwrap_or(TaskKind::Inspect);
                let versions = resolve_versions_for_requirements_tx(tx, &pid, kind, &requirements)?;
                let attempt_no = attempt_count + 1;
                let attempt_id = new_id("att");
                let workspace_path = format!("problems/{pid}/attempts/{attempt_id}/workspace");
                let log_path = format!("problems/{pid}/attempts/{attempt_id}/attempt.log");
                tx.execute(
                    "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, material_versions_json, created_at)
                     VALUES (?1,?2,?3,?4,'queued',?5,?6,?7,?8)",
                    params![
                        attempt_id,
                        tid,
                        pid,
                        attempt_no,
                        workspace_path,
                        log_path,
                        serde_json::to_string(&versions).unwrap_or_else(|_| "[]".into()),
                        now
                    ],
                )?;
                tx.execute(
                    "UPDATE tasks SET current_attempt_id=?1, attempt_count=?2, status='queued', updated_at=?3 WHERE id=?4",
                    params![attempt_id, attempt_no, now, tid],
                )?;
                let transition = p.status == "waiting_user";
                let new_version = if transition { p.control_version + 1 } else { p.control_version };
                let new_status = if transition { "running" } else { p.status.as_str() };
                tx.execute(
                    "UPDATE problems SET status=?1, control_version=?2, waiting_json=CASE WHEN ?1='running' THEN NULL ELSE waiting_json END, model_retry_count=0, updated_at=?3 WHERE id=?4",
                    params![new_status, new_version, now, pid],
                )?;
                crate::store::Store::append_event_tx(
                    tx,
                    &pid,
                    "task_retried",
                    json!({
                        "task_id": tid,
                        "attempt_id": attempt_id,
                        "attempt_no": attempt_no,
                        "reason": "human_retry",
                    }),
                    retention,
                    &now,
                )?;
                if transition {
                    let mut status_change = crate::store::StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:{}@v{}", p.status, p.control_version));
                    status_change.after_ref = Some(format!("status:running@v{new_version}"));
                    status_change.reason_code = Some("auto_resume_task_retry".to_string());
                    status_change.request_id = Some(request_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "control_changed",
                        json!({"action": "auto_resume_task_retry", "status": "running", "control_version": new_version}),
                        retention,
                        &now,
                    )?;
                }
                Ok(())
            })
            .await?;
        self.load_state(problem_id).await
    }

    pub async fn restore_snapshot(
        self: &Arc<Self>,
        problem_id: &str,
        snapshot_id: &str,
        req: RestoreRequest,
    ) -> AppResult<ProblemState> {
        let Some(record) = self.store.get_problem_record(problem_id).await? else {
            return Err(AppError::not_found("problem_not_found", "题目不存在"));
        };
        if record.status.is_finished() {
            return Err(AppError::conflict(
                "problem_finished",
                "题目已结束，不能从快照恢复",
            ));
        }
        if record.status == ProblemStatus::Stopping {
            return Err(AppError::conflict(
                "problem_stopping",
                "题目正在停止，请稍候刷新",
            ));
        }
        // Cross-problem snapshot access is rejected here: the lookup is scoped
        // to the problem in the path.
        let Some(snapshot) = self.store.get_snapshot(problem_id, snapshot_id).await? else {
            return Err(AppError::not_found(
                "snapshot_not_found",
                "该题目下不存在此快照（跨题读取已被拒绝）",
            ));
        };
        if !snapshot.recoverable {
            return Err(AppError::new(
                422,
                "snapshot_invalid",
                "快照已标记为无效，不能恢复；请选择其他有效快照或重试任务",
            ));
        }
        let request_id = req
            .request_id
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| new_id("restore"));
        let payload_hash = hash_json(&json!({
            "snapshot_id": snapshot_id,
            "expected_control_version": req.expected_control_version,
        }));
        let retention = self.store.event_retention();
        let pid = problem_id.to_string();
        let sid = snapshot_id.to_string();
        let new_attempt_id = new_id("att");
        let workspace_rel = format!("problems/{pid}/attempts/{new_attempt_id}/workspace");
        let log_rel = format!("problems/{pid}/attempts/{new_attempt_id}/attempt.log");
        let data_dir = self.data_dir().to_path_buf();
        let snapshot_for_tx = snapshot.clone();
        self.store
            .with_tx(move |tx| {
                let now = now_rfc3339();
                if record_idempotency_tx(tx, Some(&request_id), "snapshot_restore", &pid, &payload_hash, &now)? {
                    return Ok(());
                }
                let Some(p) = load_problem_tx_state(tx, &pid)? else {
                    return Err(AppError::not_found("problem_not_found", "题目不存在"));
                };
                if let Some(expected) = req.expected_control_version {
                    if expected != p.control_version {
                        return Err(stale_control_error(p.control_version, &p.status));
                    }
                }
                match p.status.as_str() {
                    "running" | "paused" | "waiting_user" | "stopped" => {}
                    "stopping" => {
                        return Err(AppError::conflict("problem_stopping", "题目正在停止，请稍候刷新"));
                    }
                    _ => {
                        return Err(AppError::conflict("problem_finished", "题目已结束，不能从快照恢复"));
                    }
                }
                let budget_json = serde_json::to_string(&p.budget).unwrap_or_else(|_| "{}".into());
                if budget_reached_now(&budget_json, p.cost_spent_usd) {
                    return Err(budget_limit_error_parts(&p.budget, p.cost_spent_usd, p.waiting.as_ref()));
                }
                let snap_row: Option<(String, String)> = tx
                    .query_row(
                        "SELECT status, task_id FROM snapshots WHERE id=?1 AND problem_id=?2",
                        params![sid, pid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((snap_status, task_id)) = snap_row else {
                    return Err(AppError::not_found("snapshot_not_found", "快照不存在"));
                };
                if snap_status != "ready" {
                    return Err(AppError::new(
                        422,
                        "snapshot_invalid",
                        "快照无效或未完整发布，不能恢复",
                    ));
                }
                let task_row: Option<(String, Option<String>, i64)> = tx
                    .query_row(
                        "SELECT status, current_attempt_id, attempt_count FROM tasks WHERE id=?1 AND problem_id=?2",
                        params![task_id, pid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((_task_status, current_attempt, attempt_count)) = task_row else {
                    return Err(AppError::not_found("task_not_found", "快照对应的任务不存在"));
                };
                // Validate and restore files into the new attempt workspace
                // before publishing any DB state. A half/corrupt snapshot fails
                // here and does not become a runnable attempt.
                let manifest = snapshots::restore_into_workspace(&data_dir, &snapshot_for_tx, &workspace_rel)
                    .map_err(|err| {
                        if err.code == "snapshot_invalid" || err.code == "snapshot_not_found" {
                            AppError::new(422, "snapshot_invalid", format!("快照校验失败，不能恢复：{}", err.message))
                        } else {
                            AppError::internal(format!("恢复快照文件失败：{}", err.message))
                        }
                    })?;
                let attempt_no = attempt_count + 1;
                let mut superseded_old: Option<String> = None;
                if let Some(old) = &current_attempt {
                    let old_status: Option<String> = tx
                        .query_row(
                            "SELECT status FROM task_attempts WHERE id=?1",
                            params![old],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if old_status.as_deref() == Some("queued") {
                        tx.execute(
                            "UPDATE task_attempts SET status='superseded', error='被从快照恢复的新运行取代', finished_at=?1 WHERE id=?2",
                            params![now, old],
                        )?;
                        superseded_old = Some(old.clone());
                    }
                }
                tx.execute(
                    "INSERT INTO task_attempts(id, task_id, problem_id, attempt_no, status, workspace_path, log_path, restored_from_snapshot_id, material_versions_json, created_at)
                     VALUES (?1,?2,?3,?4,'queued',?5,?6,?7,?8,?9)",
                    params![
                        new_attempt_id,
                        task_id,
                        pid,
                        attempt_no,
                        workspace_rel,
                        log_rel,
                        sid,
                        serde_json::to_string(&manifest.material_versions).unwrap_or_else(|_| "[]".into()),
                        now
                    ],
                )?;
                tx.execute(
                    "UPDATE tasks SET current_attempt_id=?1, attempt_count=?2, status='queued', updated_at=?3 WHERE id=?4",
                    params![new_attempt_id, attempt_no, now, task_id],
                )?;
                let mut new_status = p.status.clone();
                let mut new_version = p.control_version;
                let mut new_epoch = p.control_epoch;
                if p.status == "waiting_user" {
                    new_status = "running".to_string();
                    new_version += 1;
                } else if p.status == "stopped" {
                    new_status = "running".to_string();
                    new_version += 1;
                    new_epoch += 1;
                }
                tx.execute(
                    "UPDATE problems SET status=?1, control_version=?2, control_epoch=?3, waiting_json=CASE WHEN ?1='running' THEN NULL ELSE waiting_json END, outcome=CASE WHEN ?1='running' THEN NULL ELSE outcome END, completion_json=CASE WHEN ?1='running' THEN NULL ELSE completion_json END, retry_granted=CASE WHEN ?1='running' THEN 0 ELSE retry_granted END, model_retry_count=0, updated_at=?4 WHERE id=?5",
                    params![new_status, new_version, new_epoch, now, pid],
                )?;
                if let Some(old) = superseded_old {
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "attempt_superseded",
                        json!({"task_id": task_id, "attempt_id": old, "reason": "restored_from_snapshot"}),
                        retention,
                        &now,
                    )?;
                }
                crate::store::Store::append_event_tx(
                    tx,
                    &pid,
                    "task_restored",
                    json!({
                        "task_id": task_id,
                        "attempt_id": new_attempt_id,
                        "attempt_no": attempt_no,
                        "snapshot_id": sid,
                        "status": new_status,
                    }),
                    retention,
                    &now,
                )?;
                if new_status != p.status {
                    let change_set_id = new_id("chs");
                    let mut status_change = crate::store::StateChangeInput::new(
                        "user",
                        "local",
                        "engine",
                        "problem",
                        &pid,
                        "status_changed",
                    );
                    status_change.before_ref =
                        Some(format!("status:{}@v{}", p.status, p.control_version));
                    status_change.after_ref =
                        Some(format!("status:{new_status}@v{new_version}"));
                    status_change.reason_code = Some("auto_resume_restore".to_string());
                    status_change.request_id = Some(request_id.clone());
                    status_change.change_set_id = Some(change_set_id.clone());
                    crate::store::record_state_change_tx(tx, &pid, &status_change, &now)?;
                    if let Some(reason) = &p.waiting {
                        crate::store::resolve_open_blockers_for_reason_tx(
                            tx,
                            &pid,
                            reason.code.as_str(),
                            "user",
                            "local",
                            "engine",
                            "snapshot_restore",
                            "从快照恢复后清除对应的等待条件",
                            Some(&request_id),
                            Some(&change_set_id),
                            &now,
                        )?;
                    }
                    crate::store::Store::append_event_tx(
                        tx,
                        &pid,
                        "control_changed",
                        json!({"action": "auto_resume_restore", "status": new_status, "control_version": new_version}),
                        retention,
                        &now,
                    )?;
                }
                Ok(())
            })
            .await?;
        self.store.notify();
        self.load_state(problem_id).await
    }

    pub async fn snapshot_detail(
        &self,
        problem_id: &str,
        snapshot_id: &str,
    ) -> AppResult<SnapshotDetailResponse> {
        let Some(snapshot) = self.store.get_snapshot(problem_id, snapshot_id).await? else {
            return Err(AppError::not_found(
                "snapshot_not_found",
                "该题目下不存在此快照",
            ));
        };
        if !snapshot.recoverable {
            return Err(AppError::new(
                422,
                "snapshot_invalid",
                "快照已标记为无效，不能读取为可恢复快照",
            ));
        }
        let manifest = snapshots::validate_snapshot(self.data_dir(), &snapshot).map_err(|err| {
            if err.code == "snapshot_invalid" || err.code == "snapshot_not_found" {
                AppError::new(
                    422,
                    "snapshot_invalid",
                    format!("快照校验失败：{}", err.message),
                )
            } else {
                AppError::internal(format!("读取快照失败：{}", err.message))
            }
        })?;
        Ok(SnapshotDetailResponse {
            snapshot,
            files: manifest
                .files
                .into_iter()
                .map(|f| SnapshotFileView {
                    path: f.path,
                    sha256: f.sha256,
                    size: f.size,
                })
                .collect(),
        })
    }
}
