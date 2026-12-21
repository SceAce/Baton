//! Snapshot writing, validation, restoration and startup reconciliation.
//!
//! A snapshot is a directory under `problems/<problem_id>/snapshots/<snapshot_id>/`
//! that contains a copy of every regular file of an attempt workspace plus a
//! `manifest.json` describing them. The manifest is always written **after** the
//! files and the temporary directory is atomically renamed into place only when
//! everything succeeded, so a half-written snapshot can never be mistaken for a
//! valid one. The SQLite index row is published separately by
//! `Store::finalize_attempt` in the same transaction that records the report.
//!
//! Safety rules:
//!
//! * Workspace files are copied by reading bytes we hash, never by following
//!   symlinks. Symlinks and special files inside the workspace are skipped.
//! * Manifest paths are strictly relative; absolute paths, `..`, empty
//!   components, backslashes and control characters are rejected on both write
//!   and validation.
//! * Validation re-hashes every file and rejects symlinks, path escapes and
//!   identity mismatches (snapshot id / problem / task / attempt / attempt_no).
//! * Restoration validates everything first, clears only the target workspace
//!   and removes it again when any copy or verification step fails.
//! * Startup reconciliation never deletes an indexed snapshot directory, even
//!   when it is invalid: corrupt snapshots are kept as evidence and only their
//!   index status is reported for marking as `invalid`.

use crate::config::Faults;
use crate::store::SnapshotRecordInput;
use crate::types::{SnapshotFileView, SnapshotManifest, SnapshotView};
use crate::util::{new_id, now_rfc3339};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Manifest format understood by this implementation.
pub const SNAPSHOT_FORMAT_VERSION: u32 = 1;
/// Name of the manifest file inside a snapshot directory.
pub const MANIFEST_FILE: &str = "manifest.json";
/// Upper bound on the number of files captured in one snapshot.
pub const MAX_SNAPSHOT_FILES: usize = 5000;
/// Upper bound on the total number of bytes captured in one snapshot.
pub const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// Upper bound on the manifest size we are willing to read.
pub const MAX_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
/// Upper bound on nested directory depth inside a workspace.
const MAX_WORKSPACE_DEPTH: usize = 64;
/// Size of the streaming copy buffer.
const COPY_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotError {
    pub code: String,
    pub message: String,
}

impl SnapshotError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("snapshot_invalid", message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new("snapshot_not_found", message)
    }

    fn io(message: impl Into<String>) -> Self {
        Self::new("snapshot_io", message)
    }

    fn write_failed(message: impl Into<String>) -> Self {
        Self::new("snapshot_write_failed", message)
    }

    fn too_large(message: impl Into<String>) -> Self {
        Self::new("snapshot_too_large", message)
    }
}

impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for SnapshotError {}

#[derive(Clone, Debug, Default)]
pub struct StartupSnapshotReport {
    pub invalid_ids: Vec<String>,
    pub removed_temp_dirs: usize,
    pub removed_orphan_dirs: usize,
}

// ---------------------------------------------------------------------------
// Path and identifier validation helpers
// ---------------------------------------------------------------------------

/// Validate an identifier used as a single directory component.
fn validate_component(value: &str, what: &str) -> Result<(), SnapshotError> {
    if value.is_empty() || value.len() > 200 {
        return Err(SnapshotError::invalid(format!("{what}为空或过长")));
    }
    if value == "." || value == ".." {
        return Err(SnapshotError::invalid(format!("{what}不合法")));
    }
    if value.contains('/') || value.contains('\\') {
        return Err(SnapshotError::invalid(format!("{what}不能包含路径分隔符")));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SnapshotError::invalid(format!("{what}包含非法字符")));
    }
    Ok(())
}

fn validate_snapshot_id(id: &str) -> Result<(), SnapshotError> {
    validate_component(id, "快照编号")?;
    if id.starts_with(".tmp") {
        return Err(SnapshotError::invalid("快照编号不能使用临时目录前缀"));
    }
    Ok(())
}

fn validate_manifest_identity_field(value: &str, what: &str) -> Result<(), SnapshotError> {
    if value.is_empty() || value.len() > 400 || value.chars().any(|c| c.is_control()) {
        return Err(SnapshotError::invalid(format!("{what}不合法")));
    }
    Ok(())
}

/// Split a strictly relative path (`a/b/c`) into normal components.
///
/// Rejects empty paths, absolute paths, `.`/`..`, empty segments, backslashes,
/// NUL/control characters and overly long paths.
fn strict_rel_components(rel: &str) -> Result<Vec<String>, SnapshotError> {
    if rel.is_empty() || rel.len() > 4096 {
        return Err(SnapshotError::invalid("相对路径为空或过长"));
    }
    if rel.starts_with('/') {
        return Err(SnapshotError::invalid(format!("不允许绝对路径：{rel}")));
    }
    if rel.contains('\0') || rel.chars().any(|c| c.is_control()) {
        return Err(SnapshotError::invalid("路径包含非法控制字符"));
    }
    let mut out = Vec::new();
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(SnapshotError::invalid(format!("路径包含非法片段：{rel}")));
        }
        if segment.contains('\\') {
            return Err(SnapshotError::invalid("路径不能包含反斜杠"));
        }
        if out.len() >= 128 {
            return Err(SnapshotError::invalid("路径层级过深"));
        }
        out.push(segment.to_string());
    }
    Ok(out)
}

/// Resolve a relative path below `data_dir` while refusing symlinks and
/// escapes. Returns the lexical absolute path (which may not exist yet).
fn checked_join(
    data_dir: &Path,
    data_dir_canon: &Path,
    comps: &[String],
) -> Result<PathBuf, SnapshotError> {
    let mut cur = data_dir.to_path_buf();
    let mut existing_prefix = data_dir.to_path_buf();
    // Once a component is missing, the rest of the path is missing as well; we
    // still have to append the remaining components to build the full target.
    let mut missing = false;
    for (idx, comp) in comps.iter().enumerate() {
        cur.push(comp);
        if missing {
            continue;
        }
        let is_last = idx + 1 == comps.len();
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SnapshotError::invalid(format!(
                        "路径包含符号链接：{}",
                        cur.display()
                    )));
                }
                if !is_last && !meta.file_type().is_dir() {
                    return Err(SnapshotError::invalid(format!(
                        "路径中间部分不是目录：{}",
                        cur.display()
                    )));
                }
                existing_prefix = cur.clone();
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(err) => {
                return Err(SnapshotError::io(format!(
                    "检查路径失败（{}）：{err}",
                    cur.display()
                )));
            }
        }
    }
    if existing_prefix != data_dir {
        let canon = fs::canonicalize(&existing_prefix).map_err(|err| {
            SnapshotError::io(format!(
                "解析路径失败（{}）：{err}",
                existing_prefix.display()
            ))
        })?;
        if !canon.starts_with(data_dir_canon) {
            return Err(SnapshotError::invalid("路径越出数据目录"));
        }
    }
    Ok(cur)
}

/// Canonicalize the data root, optionally creating it for write operations.
fn canonical_data_dir(data_dir: &Path, create: bool) -> Result<PathBuf, SnapshotError> {
    if create {
        if let Err(err) = fs::create_dir_all(data_dir) {
            return Err(SnapshotError::write_failed(format!(
                "无法创建数据目录（{}）：{err}",
                data_dir.display()
            )));
        }
    }
    fs::canonicalize(data_dir).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SnapshotError::not_found(format!("数据目录不存在：{}", data_dir.display()))
        } else {
            SnapshotError::io(format!("无法解析数据目录（{}）：{err}", data_dir.display()))
        }
    })
}

/// Validate a workspace path (relative to data_dir) and reject dangerous
/// reserved locations such as `blobs/` and snapshot directories.
fn validate_workspace_components(rel: &str) -> Result<Vec<String>, SnapshotError> {
    let comps = strict_rel_components(rel)?;
    if comps.is_empty() {
        return Err(SnapshotError::invalid("工作区路径为空"));
    }
    if comps[0] == "blobs" {
        return Err(SnapshotError::invalid("工作区路径不能位于 blobs 下"));
    }
    if comps.iter().any(|c| c == "snapshots") {
        return Err(SnapshotError::invalid("工作区路径不能位于 snapshots 下"));
    }
    if comps[0] == "problems" {
        // Refuse to treat the problem root, the problem directory itself or an
        // attempts container as a workspace; those belong to other attempts.
        let shallow =
            comps.len() == 1 || comps.len() == 2 || (comps.len() == 3 && comps[2] == "attempts");
        if shallow {
            return Err(SnapshotError::invalid("工作区路径指向题目/尝试容器目录"));
        }
    }
    Ok(comps)
}

/// Validate and resolve a workspace path for writing/restoring.
fn resolve_workspace_target(
    data_dir: &Path,
    data_dir_canon: &Path,
    workspace_rel: &str,
) -> Result<PathBuf, SnapshotError> {
    let comps = validate_workspace_components(workspace_rel)?;
    checked_join(data_dir, data_dir_canon, &comps)
}

// ---------------------------------------------------------------------------
// Manifest path resolution
// ---------------------------------------------------------------------------

/// Resolve the manifest file path from a snapshot view, validating its
/// location. Returns `(absolute_path, snapshot_dir)`.
fn resolve_manifest_location(
    data_dir: &Path,
    data_dir_canon: &Path,
    snapshot: &SnapshotView,
) -> Result<(PathBuf, PathBuf), SnapshotError> {
    validate_snapshot_id(&snapshot.id)?;
    validate_component(&snapshot.problem_id, "题目编号")?;
    let raw = if snapshot.manifest_path.trim().is_empty() {
        format!(
            "problems/{}/snapshots/{}/{}",
            snapshot.problem_id, snapshot.id, MANIFEST_FILE
        )
    } else {
        snapshot.manifest_path.clone()
    };
    let comps = strict_rel_components(&raw)?;
    let Some(last) = comps.last() else {
        return Err(SnapshotError::invalid("快照清单路径为空"));
    };
    if last != MANIFEST_FILE {
        return Err(SnapshotError::invalid(
            "快照清单路径必须以 manifest.json 结尾",
        ));
    }
    let abs = checked_join(data_dir, data_dir_canon, &comps)?;
    let dir = abs
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| SnapshotError::invalid("快照清单路径没有父目录"))?;
    Ok((abs, dir))
}

// ---------------------------------------------------------------------------
// Snapshot writing
// ---------------------------------------------------------------------------

/// Write a snapshot of `workspace_rel` and atomically publish its directory.
///
/// Returns the record to hand to `Store::finalize_attempt` together with the
/// manifest that was written. Nothing is published when any step fails: the
/// `.tmp-<sid>` directory is removed (best effort) and the final `<sid>`
/// directory never exists. `faults.take_snapshot_write_failure()` injects a
/// simulated mid-write failure.
#[allow(clippy::too_many_arguments)]
pub fn write_attempt_snapshot(
    data_dir: &Path,
    problem_id: &str,
    task_id: &str,
    attempt_id: &str,
    attempt_no: i64,
    material_versions: &[String],
    workspace_rel: &str,
    faults: &Faults,
) -> Result<(SnapshotRecordInput, SnapshotManifest), SnapshotError> {
    validate_component(problem_id, "题目编号")?;
    validate_manifest_identity_field(task_id, "任务编号")?;
    validate_manifest_identity_field(attempt_id, "尝试编号")?;

    let data_dir_canon = canonical_data_dir(data_dir, true)?;
    let workspace_abs = prepare_workspace_for_write(data_dir, &data_dir_canon, workspace_rel)?;

    // Collect the regular files before creating any snapshot directory so an
    // invalid/large workspace never leaves partial artifacts behind.
    let files = collect_workspace_files(&workspace_abs)?;

    let snapshot_id = new_id("snap");
    validate_snapshot_id(&snapshot_id)?;
    let created_at = now_rfc3339();

    let snapshots_dir = data_dir.join("problems").join(problem_id).join("snapshots");
    prepare_parent_directory(&snapshots_dir, &data_dir_canon)?;

    let tmp_dir = snapshots_dir.join(format!(".tmp-{snapshot_id}"));
    let final_dir = snapshots_dir.join(&snapshot_id);
    if fs::symlink_metadata(&final_dir).is_ok() {
        return Err(SnapshotError::new(
            "snapshot_exists",
            format!("快照目录已存在：{snapshot_id}"),
        ));
    }
    if fs::symlink_metadata(&tmp_dir).is_ok() {
        // A stale temp dir with the same unique id should never happen; refuse
        // to reuse it rather than mixing contents with another write.
        return Err(SnapshotError::write_failed("临时快照目录已存在，拒绝覆盖"));
    }
    fs::create_dir(&tmp_dir).map_err(|err| {
        SnapshotError::write_failed(format!(
            "无法创建临时快照目录（{}）：{err}",
            tmp_dir.display()
        ))
    })?;

    let outcome = write_snapshot_into_temp(
        &tmp_dir,
        &final_dir,
        &workspace_abs,
        &files,
        &snapshot_id,
        problem_id,
        task_id,
        attempt_id,
        attempt_no,
        material_versions,
        created_at.clone(),
        faults,
    );

    match outcome {
        Ok((manifest, total_bytes)) => {
            let manifest_path =
                format!("problems/{problem_id}/snapshots/{snapshot_id}/{MANIFEST_FILE}");
            let record = SnapshotRecordInput {
                id: snapshot_id,
                manifest_path,
                file_count: manifest.files.len() as i64,
                total_bytes: total_bytes as i64,
                material_versions: material_versions.to_vec(),
                created_at,
            };
            Ok((record, manifest))
        }
        Err(err) => {
            // Best effort: never leave the temp directory behind on a failed
            // write, and guarantee the final directory does not exist.
            let _ = fs::remove_dir_all(&tmp_dir);
            let _ = remove_if_exists(&final_dir);
            Err(err)
        }
    }
}

/// Ensure the workspace directory exists and is a real directory inside the
/// data root. Returns its canonical path.
fn prepare_workspace_for_write(
    data_dir: &Path,
    data_dir_canon: &Path,
    workspace_rel: &str,
) -> Result<PathBuf, SnapshotError> {
    let target = resolve_workspace_target(data_dir, data_dir_canon, workspace_rel)?;
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(SnapshotError::invalid(format!(
                    "工作区路径不是普通目录：{workspace_rel}"
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&target).map_err(|err| {
                SnapshotError::write_failed(format!(
                    "无法创建工作区目录（{}）：{err}",
                    target.display()
                ))
            })?;
        }
        Err(err) => {
            return Err(SnapshotError::io(format!(
                "检查工作区路径失败（{}）：{err}",
                target.display()
            )));
        }
    }
    // Re-check after creating: it must still be a real directory inside the
    // data root (no symlink swapped in between).
    let meta = fs::symlink_metadata(&target)
        .map_err(|err| SnapshotError::io(format!("检查工作区路径失败：{err}")))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(SnapshotError::invalid(format!(
            "工作区路径不是普通目录：{workspace_rel}"
        )));
    }
    let canon = fs::canonicalize(&target)
        .map_err(|err| SnapshotError::io(format!("解析工作区路径失败：{err}")))?;
    if !canon.starts_with(data_dir_canon) {
        return Err(SnapshotError::invalid("工作区路径越出数据目录"));
    }
    Ok(canon)
}

/// Create the snapshots directory while refusing symlinked parents. Returns the
/// canonical directory path.
fn prepare_parent_directory(dir: &Path, data_dir_canon: &Path) -> Result<PathBuf, SnapshotError> {
    if let Err(err) = fs::create_dir_all(dir) {
        return Err(SnapshotError::write_failed(format!(
            "无法创建快照目录（{}）：{err}",
            dir.display()
        )));
    }
    let canon = fs::canonicalize(dir)
        .map_err(|err| SnapshotError::io(format!("解析快照目录失败：{err}")))?;
    if !canon.starts_with(data_dir_canon) {
        return Err(SnapshotError::write_failed("快照目录越出数据目录"));
    }
    Ok(canon)
}

/// Walk the workspace and return sorted relative file paths (regular files
/// only; symlinks and special files are skipped without following them).
fn collect_workspace_files(workspace_abs: &Path) -> Result<Vec<String>, SnapshotError> {
    let root_meta = fs::symlink_metadata(workspace_abs)
        .map_err(|err| SnapshotError::write_failed(format!("无法读取工作区目录：{err}")))?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(SnapshotError::invalid("工作区不是普通目录"));
    }

    let mut files: Vec<String> = Vec::new();
    let mut total_bytes: u64 = 0;
    // Iterative depth-first traversal: (directory path, relative prefix, depth).
    let mut stack: Vec<(PathBuf, String, usize)> =
        vec![(workspace_abs.to_path_buf(), String::new(), 0)];

    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth > MAX_WORKSPACE_DEPTH {
            return Err(SnapshotError::too_large("工作区目录层级过深"));
        }
        let entries = fs::read_dir(&dir).map_err(|err| {
            SnapshotError::write_failed(format!("无法读取工作区目录（{}）：{err}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry
                .map_err(|err| SnapshotError::write_failed(format!("读取工作区条目失败：{err}")))?;
            let file_type = entry.file_type().map_err(|err| {
                SnapshotError::write_failed(format!("读取工作区条目类型失败：{err}"))
            })?;
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                return Err(SnapshotError::invalid(
                    "工作区包含非 UTF-8 文件名，无法写入快照",
                ));
            };
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            // Validate the relative path now so bad names never reach a manifest.
            strict_rel_components(&rel)?;
            if file_type.is_symlink() {
                // Never follow links; they are not part of the snapshot.
                continue;
            }
            if rel == MANIFEST_FILE {
                // The manifest lives at the snapshot root under this fixed name;
                // a workspace file or directory with the same name would collide.
                return Err(SnapshotError::new(
                    "snapshot_reserved_name",
                    "工作区根目录包含保留名称 manifest.json，无法写入快照",
                ));
            }
            if file_type.is_dir() {
                stack.push((entry.path(), rel, depth + 1));
                continue;
            }
            if !file_type.is_file() {
                // Sockets, FIFOs, devices: skip.
                continue;
            }
            let meta = entry.metadata().map_err(|err| {
                SnapshotError::write_failed(format!("读取文件元数据失败（{rel}）：{err}"))
            })?;
            if files.len() >= MAX_SNAPSHOT_FILES {
                return Err(SnapshotError::too_large(format!(
                    "工作区文件数超过快照上限（{MAX_SNAPSHOT_FILES}）"
                )));
            }
            total_bytes = total_bytes.saturating_add(meta.len());
            if total_bytes > MAX_SNAPSHOT_TOTAL_BYTES {
                return Err(SnapshotError::too_large(
                    "工作区总大小超过快照上限（512 MiB）",
                ));
            }
            files.push(rel);
        }
    }
    files.sort();
    Ok(files)
}

#[allow(clippy::too_many_arguments)]
fn write_snapshot_into_temp(
    tmp_dir: &Path,
    final_dir: &Path,
    workspace_abs: &Path,
    files: &[String],
    snapshot_id: &str,
    problem_id: &str,
    task_id: &str,
    attempt_id: &str,
    attempt_no: i64,
    material_versions: &[String],
    created_at: String,
    faults: &Faults,
) -> Result<(SnapshotManifest, u64), SnapshotError> {
    let injected_failure = faults.take_snapshot_write_failure();
    let mut manifest_files: Vec<SnapshotFileView> = Vec::with_capacity(files.len());
    let mut total_bytes: u64 = 0;

    for rel in files {
        let source = workspace_abs.join(rel);
        let destination = tmp_dir.join(rel);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                SnapshotError::write_failed(format!("创建快照子目录失败（{rel}）：{err}"))
            })?;
        }
        let remaining = MAX_SNAPSHOT_TOTAL_BYTES.saturating_sub(total_bytes);
        let (size, sha256) = copy_file_with_hash(&source, &destination, remaining)?;
        total_bytes = total_bytes.saturating_add(size);
        manifest_files.push(SnapshotFileView {
            path: rel.clone(),
            sha256,
            size,
        });
        if injected_failure {
            // Simulate a crash part-way through writing: at least one file has
            // already been written into the temp directory by this point.
            return Err(SnapshotError::write_failed(
                "快照写入失败（注入故障：模拟写入中途失败）",
            ));
        }
    }

    if injected_failure {
        // Empty workspace: leave a partial temp artifact then fail so tests can
        // distinguish "nothing to write" from an injected failure.
        let _ = fs::write(tmp_dir.join(".partial-write"), b"partial");
        return Err(SnapshotError::write_failed(
            "快照写入失败（注入故障：模拟写入中途失败）",
        ));
    }

    let manifest = SnapshotManifest {
        snapshot_id: snapshot_id.to_string(),
        problem_id: problem_id.to_string(),
        task_id: task_id.to_string(),
        attempt_id: attempt_id.to_string(),
        attempt_no,
        material_versions: material_versions.to_vec(),
        files: manifest_files,
        created_at,
        format_version: SNAPSHOT_FORMAT_VERSION,
    };

    // Files are complete; now write the manifest and flush it to disk.
    let manifest_path = tmp_dir.join(MANIFEST_FILE);
    let mut bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| SnapshotError::write_failed(format!("序列化快照清单失败：{err}")))?;
    bytes.push(b'\n');
    {
        let mut file = File::create(&manifest_path)
            .map_err(|err| SnapshotError::write_failed(format!("写入快照清单失败：{err}")))?;
        file.write_all(&bytes)
            .map_err(|err| SnapshotError::write_failed(format!("写入快照清单失败：{err}")))?;
        file.sync_all()
            .map_err(|err| SnapshotError::write_failed(format!("同步快照清单失败：{err}")))?;
    }
    sync_dir_best_effort(tmp_dir);

    // Publish atomically. Refuse to replace anything that appeared meanwhile.
    if fs::symlink_metadata(final_dir).is_ok() {
        return Err(SnapshotError::new(
            "snapshot_exists",
            "目标快照目录已存在，拒绝覆盖",
        ));
    }
    fs::rename(tmp_dir, final_dir)
        .map_err(|err| SnapshotError::write_failed(format!("提交快照目录失败：{err}")))?;
    if let Some(parent) = final_dir.parent() {
        sync_dir_best_effort(parent);
    }
    Ok((manifest, total_bytes))
}

/// Preserve source permission bits (including executable bits) on a copied
/// file while guaranteeing the owner can still read/write it.
#[cfg(unix)]
fn set_permissions_from_meta(
    source_meta: &fs::Metadata,
    destination: &Path,
) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = (source_meta.permissions().mode() & 0o777) | 0o600;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_permissions_from_meta(
    _source_meta: &fs::Metadata,
    _destination: &Path,
) -> std::io::Result<()> {
    Ok(())
}

/// Copy `source` to `destination` while hashing the bytes actually written.
/// Refuses symlinks and non-regular files. Returns `(bytes, sha256)`.
fn copy_file_with_hash(
    source: &Path,
    destination: &Path,
    remaining_limit: u64,
) -> Result<(u64, String), SnapshotError> {
    let meta = fs::symlink_metadata(source)
        .map_err(|err| SnapshotError::write_failed(format!("读取源文件失败：{err}")))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(SnapshotError::write_failed(format!(
            "源路径不是普通文件：{}",
            source.display()
        )));
    }
    if meta.len() > remaining_limit {
        return Err(SnapshotError::too_large(
            "工作区总大小超过快照上限（512 MiB）",
        ));
    }
    let mut reader = File::open(source)
        .map_err(|err| SnapshotError::write_failed(format!("打开源文件失败：{err}")))?;
    let mut writer = File::create(destination)
        .map_err(|err| SnapshotError::write_failed(format!("创建快照文件失败：{err}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|err| SnapshotError::write_failed(format!("读取源文件失败：{err}")))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > remaining_limit {
            return Err(SnapshotError::too_large(
                "工作区总大小超过快照上限（512 MiB）",
            ));
        }
        hasher.update(&buffer[..n]);
        writer
            .write_all(&buffer[..n])
            .map_err(|err| SnapshotError::write_failed(format!("写入快照文件失败：{err}")))?;
    }
    writer
        .sync_all()
        .map_err(|err| SnapshotError::write_failed(format!("同步快照文件失败：{err}")))?;
    set_permissions_from_meta(&meta, destination)
        .map_err(|err| SnapshotError::write_failed(format!("设置快照文件权限失败：{err}")))?;
    Ok((total, crate::util::hex_encode(&hasher.finalize())))
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

// ---------------------------------------------------------------------------
// Snapshot validation
// ---------------------------------------------------------------------------

/// Validate a snapshot against its manifest and files.
///
/// Checks the manifest path is safely below the data root, the manifest
/// identity matches the index view, `format_version == 1`, file count / total
/// size match the index, and every listed file exists as a regular (non
/// symlink) file with the recorded size and SHA-256.
pub fn validate_snapshot(
    data_dir: &Path,
    snapshot: &SnapshotView,
) -> Result<SnapshotManifest, SnapshotError> {
    validate_snapshot_id(&snapshot.id)?;
    validate_component(&snapshot.problem_id, "题目编号")?;
    validate_manifest_identity_field(&snapshot.task_id, "任务编号")?;
    validate_manifest_identity_field(&snapshot.attempt_id, "尝试编号")?;

    let data_dir_canon = canonical_data_dir(data_dir, false).map_err(|err| {
        if err.code == "snapshot_not_found" {
            SnapshotError::invalid("数据目录不存在，无法校验快照")
        } else {
            err
        }
    })?;

    let (manifest_abs, snapshot_dir) =
        resolve_manifest_location(data_dir, &data_dir_canon, snapshot)?;

    let manifest_meta = fs::symlink_metadata(&manifest_abs).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SnapshotError::invalid("快照清单不存在")
        } else {
            SnapshotError::io(format!("读取快照清单失败：{err}"))
        }
    })?;
    if manifest_meta.file_type().is_symlink() || !manifest_meta.file_type().is_file() {
        return Err(SnapshotError::invalid("快照清单不是普通文件或为符号链接"));
    }
    if manifest_meta.len() > MAX_MANIFEST_BYTES {
        return Err(SnapshotError::invalid("快照清单过大"));
    }
    let raw = fs::read(&manifest_abs)
        .map_err(|err| SnapshotError::io(format!("读取快照清单失败：{err}")))?;
    let manifest: SnapshotManifest = serde_json::from_slice(&raw)
        .map_err(|err| SnapshotError::invalid(format!("快照清单解析失败：{err}")))?;

    if manifest.format_version != SNAPSHOT_FORMAT_VERSION {
        return Err(SnapshotError::invalid(format!(
            "不支持的快照格式版本：{}",
            manifest.format_version
        )));
    }
    if manifest.snapshot_id != snapshot.id {
        return Err(SnapshotError::invalid(
            "快照清单的 snapshot_id 与索引不一致",
        ));
    }
    if manifest.problem_id != snapshot.problem_id {
        return Err(SnapshotError::invalid("快照清单的 problem_id 与索引不一致"));
    }
    if manifest.task_id != snapshot.task_id {
        return Err(SnapshotError::invalid("快照清单的 task_id 与索引不一致"));
    }
    if manifest.attempt_id != snapshot.attempt_id {
        return Err(SnapshotError::invalid("快照清单的 attempt_id 与索引不一致"));
    }
    if manifest.attempt_no != snapshot.attempt_no {
        return Err(SnapshotError::invalid("快照清单的 attempt_no 与索引不一致"));
    }
    if manifest.files.len() > MAX_SNAPSHOT_FILES {
        return Err(SnapshotError::invalid("快照文件数量超过上限"));
    }

    let snapshot_dir_canon = fs::canonicalize(&snapshot_dir)
        .map_err(|err| SnapshotError::invalid(format!("无法解析快照目录：{err}")))?;
    if !snapshot_dir_canon.starts_with(&data_dir_canon) {
        return Err(SnapshotError::invalid("快照目录越出数据目录"));
    }

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut total_bytes: u64 = 0;
    for file in &manifest.files {
        // Path safety: relative, no traversal, no weird separators.
        strict_rel_components(&file.path)?;
        if !seen.insert(file.path.clone()) {
            return Err(SnapshotError::invalid(format!(
                "快照清单包含重复文件路径：{}",
                file.path
            )));
        }
        if file.sha256.len() != 64 || !file.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(SnapshotError::invalid(format!(
                "快照清单中的 sha256 不合法：{}",
                file.path
            )));
        }
        if file.size > MAX_SNAPSHOT_TOTAL_BYTES {
            return Err(SnapshotError::invalid("快照文件大小超过上限"));
        }
        total_bytes = total_bytes.saturating_add(file.size);
        if total_bytes > MAX_SNAPSHOT_TOTAL_BYTES {
            return Err(SnapshotError::invalid("快照总大小超过上限"));
        }
        verify_snapshot_file(&snapshot_dir_canon, file)?;
    }

    // A path may not be both a file and a directory prefix of another file.
    let sorted: Vec<&String> = seen.iter().collect();
    for (idx, path) in sorted.iter().enumerate() {
        let prefix = format!("{path}/");
        if let Some(next) = sorted.get(idx + 1) {
            if next.starts_with(&prefix) {
                return Err(SnapshotError::invalid(format!(
                    "快照清单中的文件路径冲突：{path} 与 {next}"
                )));
            }
        }
    }

    // Index record consistency.
    if snapshot.file_count != manifest.files.len() as i64 {
        return Err(SnapshotError::invalid(format!(
            "快照文件数与索引不一致：索引 {}，清单 {}",
            snapshot.file_count,
            manifest.files.len()
        )));
    }
    if snapshot.total_bytes != total_bytes as i64 {
        return Err(SnapshotError::invalid(format!(
            "快照总大小与索引不一致：索引 {}，清单 {}",
            snapshot.total_bytes, total_bytes
        )));
    }

    Ok(manifest)
}

/// Verify one manifest entry below the canonical snapshot directory.
fn verify_snapshot_file(
    snapshot_dir_canon: &Path,
    file: &SnapshotFileView,
) -> Result<(), SnapshotError> {
    let comps = strict_rel_components(&file.path)?;
    let mut cur = snapshot_dir_canon.to_path_buf();
    for (idx, comp) in comps.iter().enumerate() {
        cur.push(comp);
        let is_last = idx + 1 == comps.len();
        let meta = fs::symlink_metadata(&cur).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                SnapshotError::invalid(format!("快照缺少文件：{}", file.path))
            } else {
                SnapshotError::io(format!("读取快照文件元数据失败（{}）：{err}", file.path))
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(SnapshotError::invalid(format!(
                "快照文件路径包含符号链接：{}",
                file.path
            )));
        }
        if is_last {
            if !meta.file_type().is_file() {
                return Err(SnapshotError::invalid(format!(
                    "快照条目不是普通文件：{}",
                    file.path
                )));
            }
        } else if !meta.file_type().is_dir() {
            return Err(SnapshotError::invalid(format!(
                "快照文件路径的父级不是目录：{}",
                file.path
            )));
        }
    }
    let canon = fs::canonicalize(&cur)
        .map_err(|err| SnapshotError::invalid(format!("无法解析快照文件：{err}")))?;
    if !canon.starts_with(snapshot_dir_canon) {
        return Err(SnapshotError::invalid(format!(
            "快照文件路径越界：{}",
            file.path
        )));
    }
    let meta = fs::symlink_metadata(&cur)
        .map_err(|err| SnapshotError::invalid(format!("读取快照文件失败：{err}")))?;
    if meta.len() != file.size {
        return Err(SnapshotError::invalid(format!(
            "快照文件大小不匹配：{}（清单 {}，实际 {}）",
            file.path,
            file.size,
            meta.len()
        )));
    }
    let actual = hash_file(&cur).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => {
            SnapshotError::invalid(format!("快照缺少文件：{}", file.path))
        }
        _ => SnapshotError::io(format!("读取快照文件失败（{}）：{err}", file.path)),
    })?;
    if actual != file.sha256 {
        return Err(SnapshotError::invalid(format!(
            "快照文件哈希不匹配：{}",
            file.path
        )));
    }
    Ok(())
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(crate::util::hex_encode(&hasher.finalize()))
}

// ---------------------------------------------------------------------------
// Snapshot restoration
// ---------------------------------------------------------------------------

/// Restore a validated snapshot into a fresh workspace directory.
///
/// The target workspace (`new_workspace_rel`, relative to `data_dir`) is
/// cleared and recreated; only files listed in the manifest are written. The
/// source snapshot and any other attempt workspaces are never modified. On any
/// failure the target directory is removed again so no half-restored workspace
/// can look usable.
pub fn restore_into_workspace(
    data_dir: &Path,
    snapshot: &SnapshotView,
    new_workspace_rel: &str,
) -> Result<SnapshotManifest, SnapshotError> {
    validate_snapshot_id(&snapshot.id)?;
    if snapshot.status != "ready" || !snapshot.recoverable {
        return Err(SnapshotError::invalid(format!(
            "快照状态不可恢复：{}",
            if snapshot.status.is_empty() {
                "unknown"
            } else {
                snapshot.status.as_str()
            }
        )));
    }
    let data_dir_canon = canonical_data_dir(data_dir, false).map_err(|err| {
        if err.code == "snapshot_not_found" {
            SnapshotError::not_found("数据目录不存在，无法恢复快照")
        } else {
            err
        }
    })?;

    // Distinguish "snapshot does not exist" from "snapshot exists but corrupt".
    let (manifest_abs, snapshot_dir) =
        resolve_manifest_location(data_dir, &data_dir_canon, snapshot)?;
    match fs::symlink_metadata(&manifest_abs) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(SnapshotError::invalid("快照清单不是普通文件或为符号链接"));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(SnapshotError::not_found(format!(
                "快照不存在或清单缺失：{}",
                snapshot.id
            )));
        }
        Err(err) => {
            return Err(SnapshotError::io(format!("读取快照清单失败：{err}")));
        }
    }

    let manifest = validate_snapshot(data_dir, snapshot)?;
    let snapshot_dir_canon = fs::canonicalize(&snapshot_dir)
        .map_err(|err| SnapshotError::invalid(format!("无法解析快照目录：{err}")))?;
    if !snapshot_dir_canon.starts_with(&data_dir_canon) {
        return Err(SnapshotError::invalid("快照目录越出数据目录"));
    }

    let target = resolve_workspace_target(data_dir, &data_dir_canon, new_workspace_rel)?;
    prepare_restore_target(&target, &data_dir_canon, new_workspace_rel)?;

    let restore_result = (|| -> Result<(), SnapshotError> {
        fs::create_dir_all(&target).map_err(|err| {
            SnapshotError::io(format!(
                "无法创建恢复目标目录（{}）：{err}",
                target.display()
            ))
        })?;
        let target_canon = fs::canonicalize(&target)
            .map_err(|err| SnapshotError::io(format!("解析恢复目标目录失败：{err}")))?;
        if !target_canon.starts_with(&data_dir_canon) {
            return Err(SnapshotError::invalid("恢复目标越出数据目录"));
        }
        for file in &manifest.files {
            let source = snapshot_dir_canon.join(&file.path);
            let destination = target_canon.join(&file.path);
            copy_and_verify_restored(&source, &destination, file)?;
        }
        Ok(())
    })();

    match restore_result {
        Ok(()) => Ok(manifest),
        Err(err) => {
            let cleanup_failed =
                fs::remove_dir_all(&target).is_err() && fs::symlink_metadata(&target).is_ok();
            if cleanup_failed {
                return Err(SnapshotError::new(
                    err.code,
                    format!(
                        "{}；且清理未完成的恢复目录失败：{}",
                        err.message,
                        target.display()
                    ),
                ));
            }
            Err(err)
        }
    }
}

/// Validate that the restore target can be safely cleared and recreated.
fn prepare_restore_target(
    target: &Path,
    data_dir_canon: &Path,
    new_workspace_rel: &str,
) -> Result<(), SnapshotError> {
    // `resolve_workspace_target` already checked components, symlinks and
    // containment of the existing prefix. Now inspect the target itself.
    match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SnapshotError::invalid(format!(
                    "恢复目标不能是符号链接：{new_workspace_rel}"
                )));
            }
            if meta.file_type().is_dir() {
                // Clear only the target workspace directory itself.
                fs::remove_dir_all(target).map_err(|err| {
                    SnapshotError::io(format!(
                        "无法清空恢复目标目录（{}）：{err}",
                        target.display()
                    ))
                })?;
            } else {
                return Err(SnapshotError::io(format!(
                    "恢复目标已存在且不是目录：{new_workspace_rel}"
                )));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(SnapshotError::io(format!(
                "检查恢复目标失败（{}）：{err}",
                target.display()
            )));
        }
    }
    // Ensure the (now possibly absent) target's parent chain is still safe.
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| SnapshotError::io(format!("无法创建恢复目标的父目录：{err}")))?;
        let parent_canon = fs::canonicalize(parent)
            .map_err(|err| SnapshotError::io(format!("解析恢复目标父目录失败：{err}")))?;
        if !parent_canon.starts_with(data_dir_canon) {
            return Err(SnapshotError::invalid("恢复目标越出数据目录"));
        }
    }
    Ok(())
}

/// Copy one snapshot file into the restored workspace and verify the written
/// copy by re-reading it (size and SHA-256). Creates parent directories.
fn copy_and_verify_restored(
    source: &Path,
    destination: &Path,
    expected: &SnapshotFileView,
) -> Result<(), SnapshotError> {
    let meta = fs::symlink_metadata(source).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SnapshotError::invalid(format!("快照缺少文件：{}", expected.path))
        } else {
            SnapshotError::io(format!("读取快照文件失败（{}）：{err}", expected.path))
        }
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(SnapshotError::invalid(format!(
            "快照条目不是普通文件：{}",
            expected.path
        )));
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            SnapshotError::io(format!(
                "创建恢复文件父目录失败（{}）：{err}",
                expected.path
            ))
        })?;
    }
    let mut reader = File::open(source).map_err(|err| {
        SnapshotError::io(format!("打开快照文件失败（{}）：{err}", expected.path))
    })?;
    let mut writer = File::create(destination).map_err(|err| {
        SnapshotError::io(format!("创建恢复文件失败（{}）：{err}", expected.path))
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buffer).map_err(|err| {
            SnapshotError::io(format!("读取快照文件失败（{}）：{err}", expected.path))
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected.size {
            return Err(SnapshotError::invalid(format!(
                "快照文件大小超过清单记录：{}",
                expected.path
            )));
        }
        hasher.update(&buffer[..n]);
        writer.write_all(&buffer[..n]).map_err(|err| {
            SnapshotError::io(format!("写入恢复文件失败（{}）：{err}", expected.path))
        })?;
    }
    writer.sync_all().map_err(|err| {
        SnapshotError::io(format!("同步恢复文件失败（{}）：{err}", expected.path))
    })?;
    let copied_sha = crate::util::hex_encode(&hasher.finalize());
    if total != expected.size || copied_sha != expected.sha256 {
        return Err(SnapshotError::invalid(format!(
            "快照源文件内容与清单不一致：{}",
            expected.path
        )));
    }
    set_permissions_from_meta(&meta, destination).map_err(|err| {
        SnapshotError::io(format!("设置恢复文件权限失败（{}）：{err}", expected.path))
    })?;

    // Verify the file that actually landed in the workspace.
    let dest_meta = fs::symlink_metadata(destination).map_err(|err| {
        SnapshotError::io(format!("读取恢复文件失败（{}）：{err}", expected.path))
    })?;
    if dest_meta.file_type().is_symlink() || !dest_meta.file_type().is_file() {
        return Err(SnapshotError::io(format!(
            "恢复文件不是普通文件：{}",
            expected.path
        )));
    }
    if dest_meta.len() != expected.size {
        return Err(SnapshotError::invalid(format!(
            "恢复后的文件大小不匹配：{}",
            expected.path
        )));
    }
    let actual = hash_file(destination).map_err(|err| {
        SnapshotError::io(format!("校验恢复文件失败（{}）：{err}", expected.path))
    })?;
    if actual != expected.sha256 {
        return Err(SnapshotError::invalid(format!(
            "恢复后的文件哈希不匹配：{}",
            expected.path
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Startup reconciliation
// ---------------------------------------------------------------------------

/// Validate indexed snapshots and clean up temporary or unindexed snapshot
/// directories left behind by interrupted writes or crashes.
///
/// * Only snapshots whose index status is `ready` (or marked recoverable) are
///   validated; failures are returned in `invalid_ids` so the caller can mark
///   them `invalid`.
/// * Indexed snapshot directories are never deleted, even invalid ones.
/// * `.tmp*` directories and directories not referenced by any supplied
///   snapshot are removed from `problems/*/snapshots/` only.
pub fn reconcile_startup(
    data_dir: &Path,
    snapshots: &[SnapshotView],
) -> Result<StartupSnapshotReport, SnapshotError> {
    let mut report = StartupSnapshotReport::default();

    let mut seen_invalid: BTreeSet<String> = BTreeSet::new();
    for snapshot in snapshots {
        let ready = snapshot.status == "ready" || snapshot.recoverable;
        if !ready {
            continue;
        }
        if let Err(err) = validate_snapshot(data_dir, snapshot) {
            tracing::warn!(
                snapshot_id = %snapshot.id,
                code = %err.code,
                error = %err.message,
                "snapshot failed startup validation"
            );
            if seen_invalid.insert(snapshot.id.clone()) {
                report.invalid_ids.push(snapshot.id.clone());
            }
        }
    }

    // Build the protected directory names from every indexed row (including
    // invalid ones) so evidence directories are never removed. Protection is
    // by snapshot id / manifest directory name globally: a row whose index
    // fields disagree with its manifest location is reported invalid but its
    // files must still be kept as evidence.
    let mut protected: BTreeSet<String> = BTreeSet::new();
    for snapshot in snapshots {
        protected.insert(snapshot.id.clone());
        if let Ok(comps) = strict_rel_components(&snapshot.manifest_path) {
            // Recognize `.../snapshots/<dir>/manifest.json` and protect <dir>.
            if comps.len() >= 3
                && comps[comps.len() - 1] == MANIFEST_FILE
                && comps[comps.len() - 3] == "snapshots"
            {
                protected.insert(comps[comps.len() - 2].clone());
            }
        }
    }

    let problems_dir = data_dir.join("problems");
    let problems_meta = match fs::symlink_metadata(&problems_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(err) => {
            return Err(SnapshotError::io(format!(
                "扫描题目目录失败（{}）：{err}",
                problems_dir.display()
            )));
        }
    };
    if problems_meta.file_type().is_symlink() || !problems_meta.file_type().is_dir() {
        return Ok(report);
    }
    let problem_entries = fs::read_dir(&problems_dir)
        .map_err(|err| SnapshotError::io(format!("扫描题目目录失败：{err}")))?;

    for problem_entry in problem_entries {
        let problem_entry = match problem_entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let problem_meta = match problem_entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if problem_meta.is_symlink() || !problem_meta.is_dir() {
            continue;
        }
        let snapshots_dir = problem_entry.path().join("snapshots");
        let snapshots_meta = match fs::symlink_metadata(&snapshots_dir) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if snapshots_meta.file_type().is_symlink() || !snapshots_meta.file_type().is_dir() {
            continue;
        }
        let entries = match fs::read_dir(&snapshots_dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            let name = entry.file_name().to_string_lossy().to_string();
            let file_type = match entry.file_type() {
                Ok(kind) => kind,
                Err(_) => continue,
            };
            // Only real directories are snapshot candidates; never follow links.
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let is_temp = name.starts_with(".tmp") || name.contains(".tmp");
            if is_temp {
                if fs::remove_dir_all(entry.path()).is_ok() {
                    report.removed_temp_dirs += 1;
                }
                continue;
            }
            if !protected.contains(&name) && fs::remove_dir_all(entry.path()).is_ok() {
                report.removed_orphan_dirs += 1;
            }
        }
    }

    Ok(report)
}

// `strict_rel_components` is also used by tests and internal helpers.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::sha256_hex;
    use tempfile::TempDir;

    fn view_from_record(
        record: &SnapshotRecordInput,
        problem_id: &str,
        task_id: &str,
        attempt_id: &str,
        attempt_no: i64,
    ) -> SnapshotView {
        SnapshotView {
            id: record.id.clone(),
            problem_id: problem_id.to_string(),
            task_id: task_id.to_string(),
            attempt_id: attempt_id.to_string(),
            attempt_no,
            status: "ready".to_string(),
            recoverable: true,
            file_count: record.file_count,
            total_bytes: record.total_bytes,
            material_versions: record.material_versions.clone(),
            manifest_path: record.manifest_path.clone(),
            created_at: record.created_at.clone(),
        }
    }

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn write_sample(
        dir: &Path,
        faults: &Faults,
        pid: &str,
        tid: &str,
        aid: &str,
        attempt_no: i64,
        material_versions: &[String],
        files: &[(&str, &[u8])],
    ) -> (SnapshotRecordInput, SnapshotManifest, SnapshotView) {
        let workspace_rel = format!("problems/{pid}/attempts/{aid}/workspace");
        for (rel, content) in files {
            write_file(&dir.join(&workspace_rel).join(rel), content);
        }
        let (record, manifest) = write_attempt_snapshot(
            dir,
            pid,
            tid,
            aid,
            attempt_no,
            material_versions,
            &workspace_rel,
            faults,
        )
        .unwrap();
        let view = view_from_record(&record, pid, tid, aid, attempt_no);
        (record, manifest, view)
    }

    #[test]
    fn write_validate_restore_roundtrip_preserves_old_snapshots() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let pid = "p1";
        let tid = "t1";
        let aid1 = "a1";
        let versions = vec!["m1".to_string(), "m2".to_string()];
        let (record1, manifest1, view1) = write_sample(
            dir,
            &faults,
            pid,
            tid,
            aid1,
            1,
            &versions,
            &[
                ("notes.txt", b"alpha\nbeta\nalpha\n"),
                ("sub/empty.bin", b""),
                ("sub/deep/data.bin", &[0u8, 1, 2, 255, 10]),
            ],
        );
        assert_eq!(manifest1.snapshot_id, record1.id);
        assert_eq!(manifest1.problem_id, pid);
        assert_eq!(manifest1.task_id, tid);
        assert_eq!(manifest1.attempt_id, aid1);
        assert_eq!(manifest1.attempt_no, 1);
        assert_eq!(manifest1.material_versions, versions);
        assert_eq!(manifest1.format_version, 1);
        assert_eq!(manifest1.files.len(), 3);
        assert_eq!(record1.file_count, 3);
        assert_eq!(
            record1.manifest_path,
            format!("problems/{pid}/snapshots/{}/manifest.json", record1.id)
        );
        assert_eq!(manifest1.created_at, record1.created_at);
        let expected_total: u64 = manifest1.files.iter().map(|f| f.size).sum();
        assert_eq!(record1.total_bytes as u64, expected_total);
        let paths: Vec<&str> = manifest1.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["notes.txt", "sub/deep/data.bin", "sub/empty.bin"]
        );

        let validated = validate_snapshot(dir, &view1).unwrap();
        assert_eq!(validated.snapshot_id, record1.id);

        // Restore into a fresh attempt workspace.
        let restore_rel = "problems/p1/attempts/a2/workspace";
        let restored = restore_into_workspace(dir, &view1, restore_rel).unwrap();
        assert_eq!(restored.snapshot_id, record1.id);
        let restored_root = dir.join(restore_rel);
        assert_eq!(
            fs::read(restored_root.join("notes.txt")).unwrap(),
            b"alpha\nbeta\nalpha\n"
        );
        assert_eq!(
            fs::read(restored_root.join("sub/deep/data.bin")).unwrap(),
            vec![0u8, 1, 2, 255, 10]
        );
        assert_eq!(
            fs::read(restored_root.join("sub/empty.bin")).unwrap().len(),
            0
        );
        // Restored files are not symlinks and no extra files appear.
        assert!(fs::symlink_metadata(restored_root.join("notes.txt"))
            .unwrap()
            .file_type()
            .is_file());
        assert!(!restored_root.join("manifest.json").exists());

        // A second snapshot of a modified workspace must not disturb the first.
        let aid2 = "a2b";
        let (record2, _manifest2, view2) = write_sample(
            dir,
            &faults,
            pid,
            tid,
            aid2,
            2,
            &versions,
            &[("notes.txt", b"changed\n")],
        );
        assert_ne!(record1.id, record2.id);
        assert_eq!(validate_snapshot(dir, &view1).unwrap().files.len(), 3);
        assert_eq!(validate_snapshot(dir, &view2).unwrap().files.len(), 1);

        // Restoring the old snapshot still yields the old content, and the old
        // attempt workspace is untouched.
        let restore_rel2 = "problems/p1/attempts/a3/workspace";
        restore_into_workspace(dir, &view1, restore_rel2).unwrap();
        assert_eq!(
            fs::read(dir.join(restore_rel2).join("notes.txt")).unwrap(),
            b"alpha\nbeta\nalpha\n"
        );
        assert_eq!(
            fs::read(dir.join("problems/p1/attempts/a1/workspace/notes.txt")).unwrap(),
            b"alpha\nbeta\nalpha\n"
        );
    }

    #[test]
    fn symlinks_and_special_entries_are_not_snapshotted() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        let workspace = dir.join(workspace_rel);
        fs::create_dir_all(workspace.join("real_dir")).unwrap();
        write_file(&workspace.join("real_dir/keep.txt"), b"keep");
        write_file(&workspace.join("regular.txt"), b"regular");
        let outside = dir.join("outside.txt");
        write_file(&outside, b"secret-outside");
        let outside_dir = dir.join("outside_dir");
        write_file(&outside_dir.join("leak.txt"), b"leak");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, workspace.join("link.txt")).unwrap();
            std::os::unix::fs::symlink(&outside_dir, workspace.join("link_dir")).unwrap();
        }

        let (record, manifest) =
            write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults).unwrap();
        let paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["real_dir/keep.txt", "regular.txt"]);
        let view = view_from_record(&record, "p1", "t1", "a1", 1);
        validate_snapshot(dir, &view).unwrap();

        let restore_rel = "problems/p1/attempts/a2/workspace";
        restore_into_workspace(dir, &view, restore_rel).unwrap();
        let restored = dir.join(restore_rel);
        assert!(!restored.join("link.txt").exists());
        assert!(!restored.join("link_dir").exists());
        assert_eq!(fs::read(restored.join("regular.txt")).unwrap(), b"regular");
        // Outside data untouched.
        assert_eq!(fs::read(&outside).unwrap(), b"secret-outside");
    }

    #[test]
    fn injected_write_failure_leaves_no_final_dir_or_manifest() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        write_file(&dir.join(workspace_rel).join("notes.txt"), b"alpha\n");
        faults.fail_next_snapshot_writes(1);

        let err = write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults)
            .unwrap_err();
        assert_eq!(err.code, "snapshot_write_failed");
        assert!(err.message.contains("快照写入失败"));

        let snapshots_dir = dir.join("problems/p1/snapshots");
        let entries: Vec<String> = fs::read_dir(&snapshots_dir)
            .map(|it| {
                it.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default();
        assert!(entries.is_empty(), "unexpected entries: {entries:?}");
        assert!(fs::read_dir(&snapshots_dir)
            .map(|it| it
                .filter_map(|e| e.ok())
                .all(|e| !e.file_name().to_string_lossy().starts_with(".tmp")))
            .unwrap_or(true));

        // The injected failure is consumed; the next write succeeds.
        let (record, manifest) =
            write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults).unwrap();
        let view = view_from_record(&record, "p1", "t1", "a1", 1);
        assert_eq!(manifest.files.len(), 1);
        validate_snapshot(dir, &view).unwrap();
    }

    #[test]
    fn injected_write_failure_on_empty_workspace_also_fails_cleanly() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        fs::create_dir_all(dir.join(workspace_rel)).unwrap();
        faults.fail_next_snapshot_writes(2);
        for _ in 0..2 {
            let err = write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults)
                .unwrap_err();
            assert_eq!(err.code, "snapshot_write_failed");
            let entries: Vec<_> = fs::read_dir(dir.join("problems/p1/snapshots"))
                .unwrap()
                .filter_map(|e| e.ok())
                .collect();
            assert!(entries.is_empty(), "no snapshot artifacts may remain");
        }
        // Workspace itself is untouched and still exists.
        assert!(dir.join(workspace_rel).is_dir());
    }

    #[test]
    fn write_creates_missing_workspace_and_snapshots_empty_dirs() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        let (record, manifest) =
            write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults).unwrap();
        assert!(dir.join(workspace_rel).is_dir());
        assert!(manifest.files.is_empty());
        assert_eq!(record.file_count, 0);
        assert_eq!(record.total_bytes, 0);
        let view = view_from_record(&record, "p1", "t1", "a1", 1);
        validate_snapshot(dir, &view).unwrap();

        let restore_rel = "problems/p1/attempts/a2/workspace";
        restore_into_workspace(dir, &view, restore_rel).unwrap();
        assert!(dir.join(restore_rel).is_dir());
        assert_eq!(fs::read_dir(dir.join(restore_rel)).unwrap().count(), 0);
    }

    #[test]
    fn write_rejects_reserved_manifest_filename() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        write_file(&dir.join(workspace_rel).join("manifest.json"), b"{}");
        let err = write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults)
            .unwrap_err();
        assert_eq!(err.code, "snapshot_reserved_name");
        assert!(!dir.join("problems/p1/snapshots").exists());
    }

    #[test]
    fn write_rejects_oversized_workspace_without_artifacts() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        let workspace = dir.join(workspace_rel);
        fs::create_dir_all(&workspace).unwrap();
        let big = File::create(workspace.join("huge.bin")).unwrap();
        big.set_len(MAX_SNAPSHOT_TOTAL_BYTES + 1).unwrap();
        let err = write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults)
            .unwrap_err();
        assert_eq!(err.code, "snapshot_too_large");
        assert!(!dir.join("problems/p1/snapshots").exists());
    }

    #[test]
    fn validate_detects_tampered_and_missing_files() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let (record, _manifest, view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello"), ("b.txt", b"world")],
        );
        validate_snapshot(dir, &view).unwrap();

        let snapshot_dir = dir.join("problems/p1/snapshots").join(&record.id);
        // Same size, different content -> hash mismatch.
        fs::write(snapshot_dir.join("a.txt"), b"HELLO").unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        assert!(err.message.contains("哈希"));

        // Missing file.
        fs::remove_file(snapshot_dir.join("b.txt")).unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");

        // Restore also refuses the corrupt snapshot and leaves no target.
        let restore_rel = "problems/p1/attempts/a2/workspace";
        let err = restore_into_workspace(dir, &view, restore_rel).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        assert!(!dir.join(restore_rel).exists());
    }

    #[test]
    fn validate_rejects_path_traversal_symlink_and_field_tampering() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let (record, _manifest, view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello")],
        );
        let snapshot_dir = dir.join("problems/p1/snapshots").join(&record.id);
        let manifest_path = snapshot_dir.join("manifest.json");

        // Cross-problem view (index claims another problem/task/attempt).
        for mutate in [
            (|v: &mut SnapshotView| v.problem_id = "p2".into()) as fn(&mut SnapshotView),
            |v| v.task_id = "t2".into(),
            |v| v.attempt_id = "a2".into(),
            |v| v.attempt_no = 99,
        ] {
            let mut bad = view.clone();
            mutate(&mut bad);
            let err = validate_snapshot(dir, &bad).unwrap_err();
            assert_eq!(err.code, "snapshot_invalid", "mutation should be rejected");
        }

        // Tampered manifest identity.
        let original = fs::read_to_string(&manifest_path).unwrap();
        let mut tampered: SnapshotManifest = serde_json::from_str(&original).unwrap();
        tampered.problem_id = "p2".into();
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        fs::write(&manifest_path, &original).unwrap();

        // Format version mismatch.
        let mut tampered: SnapshotManifest = serde_json::from_str(&original).unwrap();
        tampered.format_version = 2;
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        fs::write(&manifest_path, &original).unwrap();

        // Manifest listing a path traversal file.
        let mut tampered: SnapshotManifest = serde_json::from_str(&original).unwrap();
        tampered.files[0].path = "../escape.txt".into();
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        fs::write(&manifest_path, &original).unwrap();

        // Manifest listing an absolute path.
        let mut tampered: SnapshotManifest = serde_json::from_str(&original).unwrap();
        tampered.files[0].path = "/etc/passwd".into();
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        fs::write(&manifest_path, &original).unwrap();

        // Manifest path itself escaping the data dir.
        let mut bad = view.clone();
        bad.manifest_path = "../outside/manifest.json".into();
        let err = validate_snapshot(dir, &bad).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        let mut bad = view.clone();
        bad.manifest_path = "/tmp/evil/manifest.json".into();
        let err = validate_snapshot(dir, &bad).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");

        // Snapshot file swapped for a symlink to content with the same bytes.
        let outside = dir.join("outside_same.txt");
        fs::write(&outside, b"hello").unwrap();
        fs::remove_file(snapshot_dir.join("a.txt")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, snapshot_dir.join("a.txt")).unwrap();
        let err = validate_snapshot(dir, &view).unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        assert!(err.message.contains("符号链接"));
    }

    #[test]
    fn validate_rejects_count_and_total_mismatch() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let (_record, _manifest, view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello")],
        );
        let mut bad = view.clone();
        bad.file_count = 2;
        assert_eq!(
            validate_snapshot(dir, &bad).unwrap_err().code,
            "snapshot_invalid"
        );
        let mut bad = view.clone();
        bad.total_bytes = 999;
        assert_eq!(
            validate_snapshot(dir, &bad).unwrap_err().code,
            "snapshot_invalid"
        );
    }

    #[test]
    fn restore_rejects_unsafe_targets_and_missing_snapshot() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let (_record, _manifest, view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello")],
        );
        for target in [
            "../escape",
            "/tmp/absolute-target",
            "blobs/evil",
            "problems/p1/snapshots/evil",
            "problems",
            "problems/p1",
            "problems/p1/attempts",
            "",
        ] {
            let err = restore_into_workspace(dir, &view, target).unwrap_err();
            assert!(
                matches!(err.code.as_str(), "snapshot_invalid" | "snapshot_io"),
                "target {target:?} unexpectedly produced {err:?}"
            );
        }
        // Missing snapshot id / manifest.
        let mut missing = view.clone();
        missing.id = "snap_missing".into();
        missing.manifest_path = "problems/p1/snapshots/snap_missing/manifest.json".into();
        let err =
            restore_into_workspace(dir, &missing, "problems/p1/attempts/a2/workspace").unwrap_err();
        assert_eq!(err.code, "snapshot_not_found");

        // Invalid status cannot be restored.
        let mut invalid = view.clone();
        invalid.status = "invalid".into();
        invalid.recoverable = false;
        let err =
            restore_into_workspace(dir, &invalid, "problems/p1/attempts/a2/workspace").unwrap_err();
        assert_eq!(err.code, "snapshot_invalid");
        assert!(!dir.join("problems/p1/attempts/a2/workspace").exists());

        // Target parent is an existing regular file -> clear error, no partial dir.
        fs::write(dir.join("blocked"), b"file").unwrap();
        let err = restore_into_workspace(dir, &view, "blocked/workspace").unwrap_err();
        assert!(matches!(
            err.code.as_str(),
            "snapshot_invalid" | "snapshot_io"
        ));
        assert!(!dir.join("blocked/workspace").exists());
        // Valid snapshot still intact.
        validate_snapshot(dir, &view).unwrap();
    }

    #[test]
    fn restore_clears_existing_target_and_keeps_old_attempt() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let (_record, _manifest, view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello"), ("nested/b.txt", b"world")],
        );
        // Pre-existing stale target with an extra file and a subdirectory.
        let target_rel = "problems/p1/attempts/a2/workspace";
        let target = dir.join(target_rel);
        write_file(&target.join("stale.txt"), b"stale");
        write_file(&target.join("nested/stale2.txt"), b"stale2");
        restore_into_workspace(dir, &view, target_rel).unwrap();
        assert!(!target.join("stale.txt").exists());
        assert!(!target.join("nested/stale2.txt").exists());
        assert_eq!(fs::read(target.join("a.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(target.join("nested/b.txt")).unwrap(), b"world");
        // Source attempt workspace still has exactly its original file.
        let source = dir.join("problems/p1/attempts/a1/workspace");
        assert_eq!(fs::read(source.join("a.txt")).unwrap(), b"hello");
        assert!(!source.join("stale.txt").exists());
    }

    #[test]
    fn reconcile_cleans_temps_and_orphans_and_keeps_indexed_snapshots() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        // Valid ready snapshot A.
        let (record_a, _manifest_a, view_a) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello")],
        );
        // Ready snapshot B that later gets corrupted.
        let (record_b, _manifest_b, view_b) = write_sample(
            dir,
            &faults,
            "p1",
            "t2",
            "a2",
            2,
            &[],
            &[("b.txt", b"world")],
        );
        fs::remove_file(
            dir.join("problems/p1/snapshots")
                .join(&record_b.id)
                .join("b.txt"),
        )
        .unwrap();

        // Previously invalid snapshot C: indexed but not ready; must be kept
        // and not reported again.
        let snapshots_dir = dir.join("problems/p1/snapshots");
        let c_id = "snap_already_invalid";
        write_file(&snapshots_dir.join(c_id).join("manifest.json"), b"{}");
        let view_c = SnapshotView {
            id: c_id.into(),
            problem_id: "p1".into(),
            task_id: "t3".into(),
            attempt_id: "a3".into(),
            attempt_no: 3,
            status: "invalid".into(),
            recoverable: false,
            file_count: 0,
            total_bytes: 0,
            material_versions: vec![],
            manifest_path: format!("problems/p1/snapshots/{c_id}/manifest.json"),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        };

        // Temp directories (at two problems) and orphan snapshot directories.
        write_file(
            &snapshots_dir.join(".tmp-snap_dead").join("partial.txt"),
            b"x",
        );
        write_file(
            &snapshots_dir.join("orphan_snap").join("manifest.json"),
            b"{}",
        );
        let p2_snapshots = dir.join("problems/p2/snapshots");
        write_file(&p2_snapshots.join(".tmp-snap_other").join("x"), b"x");
        write_file(&p2_snapshots.join("orphan_p2").join("x"), b"x");

        // Unrelated data that must never be touched.
        write_file(&dir.join("blobs/abc"), b"blob");
        write_file(
            &dir.join("problems/p1/attempts/a1/workspace/keep.txt"),
            b"keep",
        );
        write_file(
            &dir.join("problems/p1/attempts/a2/workspace/keep2.txt"),
            b"keep2",
        );
        write_file(&snapshots_dir.join("stray.txt"), b"file-not-dir");

        let report =
            reconcile_startup(dir, &[view_a.clone(), view_b.clone(), view_c.clone()]).unwrap();
        assert_eq!(report.invalid_ids, vec![record_b.id.clone()]);
        assert_eq!(report.removed_temp_dirs, 2);
        assert_eq!(report.removed_orphan_dirs, 2);

        // Indexed snapshots (including invalid evidence) remain.
        assert!(validate_snapshot(dir, &view_a).is_ok());
        assert!(dir
            .join("problems/p1/snapshots")
            .join(&record_a.id)
            .exists());
        assert!(dir
            .join("problems/p1/snapshots")
            .join(&record_b.id)
            .exists());
        assert!(snapshots_dir.join(c_id).exists());
        assert!(snapshots_dir.join("stray.txt").exists());
        // Temps and orphans are gone.
        assert!(!snapshots_dir.join(".tmp-snap_dead").exists());
        assert!(!snapshots_dir.join("orphan_snap").exists());
        assert!(!p2_snapshots.join(".tmp-snap_other").exists());
        assert!(!p2_snapshots.join("orphan_p2").exists());
        // Unrelated directories untouched.
        assert_eq!(fs::read(dir.join("blobs/abc")).unwrap(), b"blob");
        assert_eq!(
            fs::read(dir.join("problems/p1/attempts/a1/workspace/keep.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(
            fs::read(dir.join("problems/p1/attempts/a2/workspace/keep2.txt")).unwrap(),
            b"keep2"
        );

        // Second run is idempotent: nothing left to clean, B still reported.
        let report2 = reconcile_startup(dir, &[view_a.clone(), view_b.clone(), view_c]).unwrap();
        assert_eq!(report2.invalid_ids, vec![record_b.id]);
        assert_eq!(report2.removed_temp_dirs, 0);
        assert_eq!(report2.removed_orphan_dirs, 0);
    }

    #[test]
    fn reconcile_handles_missing_data_dir_and_cross_problem_manifest() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let report = reconcile_startup(&dir.join("nope"), &[]).unwrap();
        assert!(report.invalid_ids.is_empty());
        assert_eq!(report.removed_temp_dirs, 0);
        assert_eq!(report.removed_orphan_dirs, 0);

        // A manifest that claims another problem must be reported invalid.
        let faults = Faults::default();
        let (record, _manifest, mut view) = write_sample(
            dir,
            &faults,
            "p1",
            "t1",
            "a1",
            1,
            &[],
            &[("a.txt", b"hello")],
        );
        view.problem_id = "p2".into();
        let report = reconcile_startup(dir, &[view.clone()]).unwrap();
        assert_eq!(report.invalid_ids, vec![record.id.clone()]);
        // The indexed directory is kept even though the view is invalid.
        assert!(dir.join("problems/p1/snapshots").join(&record.id).exists());
    }

    #[test]
    fn snapshot_identity_helpers_reject_bad_components() {
        assert!(strict_rel_components("a/b.txt").is_ok());
        for bad in ["", "/abs", "../a", "a/../b", "a//b", "a\\b", "a/\0b"] {
            assert!(
                strict_rel_components(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        assert!(validate_component("p1", "id").is_ok());
        for bad in ["", ".", "..", "a/b", "a b"] {
            assert!(validate_component(bad, "id").is_err(), "{bad:?}");
        }
        // sha256 helper sanity: manifest hashes are lower-case hex.
        assert_eq!(sha256_hex(b"hello").len(), 64);
    }
    #[cfg(unix)]
    #[test]
    fn snapshot_and_restore_preserve_executable_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        let faults = Faults::default();
        let workspace_rel = "problems/p1/attempts/a1/workspace";
        let workspace = dir.join(workspace_rel);
        let script = workspace.join("run.sh");
        write_file(&script, b"#!/bin/sh\necho hi\n");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let (record, _manifest) =
            write_attempt_snapshot(dir, "p1", "t1", "a1", 1, &[], workspace_rel, &faults).unwrap();
        let snapshot_script = dir
            .join("problems/p1/snapshots")
            .join(&record.id)
            .join("run.sh");
        let snapshot_mode = fs::symlink_metadata(&snapshot_script)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            snapshot_mode & 0o111,
            0,
            "snapshot copy must retain executable bits, mode={snapshot_mode:o}"
        );

        let view = view_from_record(&record, "p1", "t1", "a1", 1);
        let restore_rel = "problems/p1/attempts/a2/workspace";
        restore_into_workspace(dir, &view, restore_rel).unwrap();
        let restored = dir.join(restore_rel).join("run.sh");
        assert_eq!(fs::read(&restored).unwrap(), b"#!/bin/sh\necho hi\n");
        let restored_mode = fs::symlink_metadata(&restored)
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(
            restored_mode & 0o111,
            0,
            "restored file must retain executable bits, mode={restored_mode:o}"
        );
        assert_eq!(restored_mode & 0o777, 0o755);
    }
}
