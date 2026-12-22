//! Attempt workspace preparation: path safety, material resolution and copying.
//!
//! All copying is one-way: original attachments are read from
//! `<data_dir>/blobs/<sha256>` and never modified. Each attempt gets its own
//! workspace directory and its own `tmp` directory (outside the workspace so
//! temporary files never leak into snapshots).

use crate::store::{ExecutionTask, Store};
use crate::types::{short_hash, Blocker, MaterialRequirement, MaterialView, TaskKind};
use crate::util::{count_lines_preserving_trailing_newline, token_frequencies};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Maximum text file size read for `text_analysis`.
pub(crate) const MAX_TEXT_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum bytes read for fingerprint local text.
pub(crate) const FINGERPRINT_LOCAL_TEXT_BYTES: usize = 256 * 1024;
/// Maximum raw bytes read for a dialogue excerpt (later truncated by chars).
pub(crate) const DIALOGUE_EXCERPT_BYTES: usize = 32 * 1024;
/// Maximum characters kept in one dialogue excerpt.
pub(crate) const DIALOGUE_EXCERPT_CHARS: usize = 4000;
/// Buffer size for streaming copies and hashing.
const COPY_BUFFER_BYTES: usize = 64 * 1024;
/// Upper bound on workspace files listed by the fallback helpers.
const MAX_LISTED_FILES: usize = 5000;

/// Absolute paths resolved for one attempt.
#[derive(Clone, Debug)]
pub(crate) struct AttemptPaths {
    /// Canonical data root.
    pub data_dir: PathBuf,
    /// Absolute workspace path.
    pub workspace_abs: PathBuf,
    /// The DB-recorded workspace path (relative to data_dir).
    pub workspace_rel: String,
    /// Absolute attempt log path, when the recorded path is safe.
    pub log_abs: Option<PathBuf>,
    /// TMPDIR handed to shell commands; never inside the workspace.
    pub tmp_dir: PathBuf,
}

fn strict_rel_components(rel: &str) -> Result<Vec<String>, String> {
    if rel.is_empty() || rel.len() > 4096 {
        return Err("路径为空或过长".into());
    }
    if rel.starts_with('/') {
        return Err(format!("不允许绝对路径：{rel}"));
    }
    if rel.contains('\0') || rel.chars().any(|c| c.is_control()) {
        return Err("路径包含非法控制字符".into());
    }
    let mut out = Vec::new();
    for segment in rel.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("路径包含非法片段：{rel}"));
        }
        if segment.contains('\\') {
            return Err("路径不能包含反斜杠".into());
        }
        out.push(segment.to_string());
    }
    Ok(out)
}

/// Join a relative path below `data_dir`, refusing symlinks and escapes.
fn checked_join(data_dir: &Path, comps: &[String]) -> Result<PathBuf, String> {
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
                    return Err(format!("路径包含符号链接：{}", cur.display()));
                }
                if !is_last && !meta.file_type().is_dir() {
                    return Err(format!("路径中间部分不是目录：{}", cur.display()));
                }
                existing_prefix = cur.clone();
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(err) => return Err(format!("检查路径失败：{err}")),
        }
    }
    if existing_prefix != data_dir {
        let canon =
            fs::canonicalize(&existing_prefix).map_err(|err| format!("解析路径失败：{err}"))?;
        if !canon.starts_with(data_dir) {
            return Err("路径越出数据目录".into());
        }
    }
    Ok(cur)
}

/// Workspace path policy shared with the snapshot module.
fn validate_workspace_components(rel: &str) -> Result<Vec<String>, String> {
    let comps = strict_rel_components(rel)?;
    if comps[0] == "blobs" {
        return Err("工作区路径不能位于 blobs 下".into());
    }
    if comps.iter().any(|c| c == "snapshots") {
        return Err("工作区路径不能位于 snapshots 下".into());
    }
    if comps[0] == "problems" {
        let shallow =
            comps.len() == 1 || comps.len() == 2 || (comps.len() == 3 && comps[2] == "attempts");
        if shallow {
            return Err("工作区路径指向题目/尝试容器目录".into());
        }
    }
    Ok(comps)
}

fn validate_log_components(rel: &str) -> Result<Vec<String>, String> {
    let comps = strict_rel_components(rel)?;
    if comps[0] == "blobs" {
        return Err("日志路径不能位于 blobs 下".into());
    }
    if comps.iter().any(|c| c == "snapshots") {
        return Err("日志路径不能位于 snapshots 下".into());
    }
    Ok(comps)
}

/// Resolve the workspace, attempt directory, tmp directory and log path.
pub(crate) fn resolve_attempt_paths(
    data_dir: &Path,
    workspace_rel: &str,
    log_rel: &str,
) -> Result<AttemptPaths, String> {
    let data_dir_canon = fs::canonicalize(data_dir)
        .map_err(|err| format!("无法解析数据目录（{}）：{err}", data_dir.display()))?;

    let workspace_comps = validate_workspace_components(workspace_rel)?;
    let workspace_abs = checked_join(&data_dir_canon, &workspace_comps)?;

    // The log path is optional: a bad/missing path only disables logging.
    let log_abs = if log_rel.trim().is_empty() {
        None
    } else {
        match validate_log_components(log_rel) {
            Ok(comps) => match checked_join(&data_dir_canon, &comps) {
                Ok(path) => {
                    if path.starts_with(&workspace_abs) || path == workspace_abs {
                        None
                    } else {
                        Some(path)
                    }
                }
                Err(_) => None,
            },
            Err(_) => None,
        }
    };

    // Attempt directory: prefer the log's parent, otherwise the workspace's
    // parent. It must never be inside the workspace (TMPDIR must stay out of
    // snapshots).
    let mut attempt_dir = log_abs
        .as_ref()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| {
            workspace_abs
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| data_dir_canon.clone())
        });
    if attempt_dir.starts_with(&workspace_abs) {
        attempt_dir = workspace_abs
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| data_dir_canon.clone());
    }
    let tmp_dir = attempt_dir.join("tmp");
    // If the fallback attempt dir still overlaps the workspace, use the data
    // root for tmp instead (never inside the workspace).
    let attempt_dir = if attempt_dir.starts_with(&workspace_abs) {
        data_dir_canon.clone()
    } else {
        attempt_dir
    };
    let tmp_dir = if attempt_dir == data_dir_canon && workspace_abs == data_dir_canon {
        data_dir_canon.join("tmp")
    } else {
        tmp_dir
    };

    let _ = attempt_dir;
    Ok(AttemptPaths {
        data_dir: data_dir_canon,
        workspace_abs,
        workspace_rel: workspace_rel.to_string(),
        log_abs,
        tmp_dir,
    })
}

/// Create the attempt tmp directory (outside the workspace).
pub(crate) fn ensure_tmp_dir(tmp_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(tmp_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                let _ = fs::remove_file(tmp_dir);
                fs::create_dir_all(tmp_dir)
                    .map_err(|err| format!("无法创建临时目录（{}）：{err}", tmp_dir.display()))?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(tmp_dir)
                .map_err(|err| format!("无法创建临时目录（{}）：{err}", tmp_dir.display()))?;
        }
        Err(err) => return Err(format!("检查临时目录失败：{err}")),
    }
    Ok(())
}

/// Create a clean workspace for a fresh (non-restored) attempt. A stale
/// directory at the same path is cleared; symlinks/files are rejected.
pub(crate) fn prepare_fresh_workspace(
    workspace_abs: &Path,
    data_dir_canon: &Path,
) -> Result<(), String> {
    match fs::symlink_metadata(workspace_abs) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "工作区路径不是普通目录：{}",
                    workspace_abs.display()
                ));
            }
            fs::remove_dir_all(workspace_abs).map_err(|err| {
                format!("无法清理旧工作区目录（{}）：{err}", workspace_abs.display())
            })?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(format!("检查工作区路径失败：{err}")),
    }
    fs::create_dir_all(workspace_abs)
        .map_err(|err| format!("无法创建工作区目录（{}）：{err}", workspace_abs.display()))?;
    let meta =
        fs::symlink_metadata(workspace_abs).map_err(|err| format!("检查工作区目录失败：{err}"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("工作区路径不是普通目录".into());
    }
    let canon =
        fs::canonicalize(workspace_abs).map_err(|err| format!("解析工作区路径失败：{err}"))?;
    if !canon.starts_with(data_dir_canon) {
        return Err("工作区路径越出数据目录".into());
    }
    Ok(())
}

/// Ensure the workspace exists as a real directory (restored attempts must not
/// be overwritten or recreated, so this only inspects).
pub(crate) fn check_restored_workspace(
    workspace_abs: &Path,
    data_dir_canon: &Path,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(workspace_abs).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!("恢复运行的工作区不存在：{}", workspace_abs.display())
        } else {
            format!("检查恢复运行的工作区失败：{err}")
        }
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err("恢复运行的工作区不是普通目录".into());
    }
    let canon = fs::canonicalize(workspace_abs)
        .map_err(|err| format!("解析恢复运行的工作区失败：{err}"))?;
    if !canon.starts_with(data_dir_canon) {
        return Err("恢复运行的工作区越出数据目录".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Material resolution and copying
// ---------------------------------------------------------------------------

/// Result of resolving and copying the attempt's materials.
#[derive(Clone, Debug, Default)]
pub(crate) struct PreparedMaterials {
    /// Resolved material versions, sorted by id (what the attempt "uses").
    pub material_versions: Vec<String>,
    /// Resolved materials sorted by id (handlers use this as the used set).
    pub used_materials: Vec<MaterialView>,
    /// Missing requirements (empty unless the task is waiting for material).
    pub waiting_blockers: Vec<Blocker>,
    /// Clear error for conflicting requirements (same name, different versions).
    pub conflict_error: Option<String>,
    /// Errors copying blobs into the workspace.
    pub copy_errors: Vec<String>,
    /// Files successfully copied (file names in the workspace root).
    pub copied_files: Vec<String>,
    /// Human-readable preparation log lines (safe for the attempt log).
    pub log_lines: Vec<String>,
}

/// Prepare the workspace contents for a fresh attempt.
///
/// * Non-empty requirements: resolve each by `name` (+ exact `sha256` when
///   pinned, otherwise the latest `version_no`), list every missing item and
///   fail clearly on same-name/different-version conflicts.
/// * Empty requirements: when the task kind uses materials, take the latest
///   version of every filename and copy it to the workspace root; a search
///   task receives an empty workspace.
pub(crate) fn prepare_materials(
    store: &Store,
    task: &ExecutionTask,
    materials: &[MaterialView],
    workspace_abs: &Path,
    requires_materials: bool,
) -> PreparedMaterials {
    let mut out = PreparedMaterials::default();

    let (selected, missing, conflict) = if !task.requirements.is_empty() {
        resolve_requirements(&task.requirements, materials)
    } else if requires_materials {
        (latest_per_filename(materials), Vec::new(), None)
    } else {
        (Vec::new(), Vec::new(), None)
    };

    let mut versions: Vec<String> = selected.iter().map(|m| m.id.clone()).collect();
    versions.sort();
    versions.dedup();
    out.material_versions = versions;

    let mut used = selected.clone();
    used.sort_by(|a, b| a.id.cmp(&b.id));
    out.used_materials = used;
    out.waiting_blockers = missing;

    if !task.requirements.is_empty() {
        if out.waiting_blockers.is_empty() {
            out.log_lines.push(format!(
                "[prepare] 解析到 {} 项需求材料，准备复制。",
                selected.len()
            ));
        } else {
            out.log_lines.push(format!(
                "[prepare] 缺少 {} 项附件：{}",
                out.waiting_blockers.len(),
                out.waiting_blockers
                    .iter()
                    .map(|b| b.message.clone())
                    .collect::<Vec<_>>()
                    .join("；")
            ));
        }
    } else if requires_materials {
        out.log_lines.push(format!(
            "[prepare] 无显式附件需求，使用每个文件名的最新版本（共 {} 项）。",
            selected.len()
        ));
    } else if task.kind == TaskKind::Search {
        out.log_lines
            .push("[prepare] 搜索任务不需要工作区材料。".to_string());
    } else {
        out.log_lines
            .push("[prepare] 工具声明不需要材料副本，工作区不复制材料。".to_string());
    }

    if let Some(conflict) = conflict {
        out.log_lines
            .push(format!("[prepare] 附件需求冲突：{conflict}"));
        out.conflict_error = Some(conflict);
        // Conflicting requirements are not copied: nothing may silently
        // overwrite another version of the same filename.
        return out;
    }

    for material in &selected {
        match copy_blob_to_workspace(store, material, workspace_abs) {
            Ok(()) => {
                out.copied_files.push(material.filename.clone());
                out.log_lines.push(format!(
                    "[prepare] 已复制附件到工作区：{}（{}，sha256 {}）",
                    material.filename,
                    material.kind.as_str(),
                    short_hash(&material.sha256)
                ));
            }
            Err(err) => {
                out.log_lines.push(format!("[prepare] 复制附件失败：{err}"));
                out.copy_errors.push(err);
            }
        }
    }

    out
}

/// Resolve requirements in their declared order.
fn resolve_requirements(
    requirements: &[MaterialRequirement],
    materials: &[MaterialView],
) -> (Vec<MaterialView>, Vec<Blocker>, Option<String>) {
    let mut selected: Vec<MaterialView> = Vec::new();
    let mut missing: Vec<Blocker> = Vec::new();
    let mut missing_keys: BTreeSet<(String, Option<String>)> = BTreeSet::new();
    // destination filename -> distinct material ids selected for it
    let mut destinations: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for req in requirements {
        let mut matches: Vec<&MaterialView> = materials
            .iter()
            .filter(|m| {
                m.filename == req.name
                    && req
                        .sha256
                        .as_deref()
                        .map(|sha| m.sha256 == sha)
                        .unwrap_or(true)
            })
            .collect();
        matches.sort_by(|a, b| {
            b.version_no
                .cmp(&a.version_no)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        match matches.first() {
            Some(material) => {
                let entry = destinations.entry(material.filename.clone()).or_default();
                if !entry.contains(&material.id) {
                    entry.push(material.id.clone());
                }
                if !selected.iter().any(|s| s.id == material.id) {
                    selected.push((*material).clone());
                }
            }
            None => {
                let key = (req.name.clone(), req.sha256.clone());
                if missing_keys.insert(key) {
                    missing.push(Blocker::missing_material(&req.name, req.sha256.as_deref()));
                }
            }
        }
    }

    let mut conflicts: Vec<String> = Vec::new();
    for (filename, ids) in &destinations {
        if ids.len() > 1 {
            let desc = ids
                .iter()
                .map(|id| {
                    materials
                        .iter()
                        .find(|m| &m.id == id)
                        .map(|m| {
                            format!(
                                "{}（版本 {}，sha256 {}）",
                                m.id,
                                m.version_no,
                                short_hash(&m.sha256)
                            )
                        })
                        .unwrap_or_else(|| id.clone())
                })
                .collect::<Vec<_>>()
                .join("、");
            conflicts.push(format!("同名文件 {filename} 需要不同版本：{desc}"));
        }
    }
    let conflict = if conflicts.is_empty() {
        None
    } else {
        Some(format!(
            "附件需求冲突，无法同时准备到同一工作区：{}",
            conflicts.join("；")
        ))
    };
    (selected, missing, conflict)
}

/// Latest version of each distinct filename, ordered by filename for stable
/// copying. Used when a material-using task has no explicit requirements.
pub(crate) fn latest_per_filename(materials: &[MaterialView]) -> Vec<MaterialView> {
    let mut best: BTreeMap<String, MaterialView> = BTreeMap::new();
    for material in materials {
        let replace = match best.get(&material.filename) {
            None => true,
            Some(current) => {
                (material.version_no, &material.created_at, &material.id)
                    > (current.version_no, &current.created_at, &current.id)
            }
        };
        if replace {
            best.insert(material.filename.clone(), material.clone());
        }
    }
    best.into_values().collect()
}

/// Select the material version for a filename input, following the same rules
/// as workspace preparation: pinned/latest requirements win when present,
/// otherwise the latest version of that filename is selected.
pub(crate) fn select_material_by_name(
    materials: &[MaterialView],
    requirements: &[MaterialRequirement],
    name: &str,
) -> Option<MaterialView> {
    if !requirements.is_empty() {
        let (selected, _, _) = resolve_requirements(requirements, materials);
        if let Some(material) = selected.into_iter().find(|m| m.filename == name) {
            return Some(material);
        }
    }
    let mut matches: Vec<&MaterialView> = materials.iter().filter(|m| m.filename == name).collect();
    matches.sort_by(|a, b| {
        b.version_no
            .cmp(&a.version_no)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    matches.first().copied().cloned()
}

/// Validate that a material filename is a safe single path component.
pub(crate) fn validate_material_filename(filename: &str) -> Result<(), String> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.chars().any(|c| c.is_control())
        || filename.chars().count() > 200
    {
        return Err(format!("附件文件名不安全，无法复制到工作区：{filename}"));
    }
    Ok(())
}

/// Resolve the read-only blob path for a material, validating the hash shape so
/// a corrupt DB row cannot point outside `blobs/`.
pub(crate) fn material_blob_path(
    store: &Store,
    material: &MaterialView,
) -> Result<PathBuf, String> {
    let sha = material.sha256.as_str();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "附件 {} 的内容指纹不合法，无法定位原件",
            material.filename
        ));
    }
    Ok(store.blob_path(sha))
}

/// Preserve the source permission bits (including executable bits) on a copy.
/// Owner read/write are always granted so internal 0444 blobs do not make workspace
/// copies read-only for ordinary analysis commands.
#[cfg(unix)]
fn apply_copy_permissions(source_meta: &fs::Metadata, destination: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let source_mode = source_meta.permissions().mode() & 0o777;
    let mode = source_mode | 0o600;
    fs::set_permissions(destination, fs::Permissions::from_mode(mode))
        .map_err(|err| format!("设置工作区副本权限失败（{}）：{err}", destination.display()))
}

#[cfg(not(unix))]
fn apply_copy_permissions(_source_meta: &fs::Metadata, _destination: &Path) -> Result<(), String> {
    Ok(())
}

/// Copy one original attachment into the workspace root, verifying the blob.
///
/// The blob is only ever opened for reading. On failure no partial file is
/// left in the workspace.
fn copy_blob_to_workspace(
    store: &Store,
    material: &MaterialView,
    workspace_abs: &Path,
) -> Result<(), String> {
    validate_material_filename(&material.filename)?;
    let blob = material_blob_path(store, material)?;
    let blob_meta = fs::symlink_metadata(&blob).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            format!(
                "原始附件缺失（blob 不存在）：{}（sha256 {}）",
                material.filename,
                short_hash(&material.sha256)
            )
        } else {
            format!("读取原始附件失败（{}）：{err}", material.filename)
        }
    })?;
    if blob_meta.file_type().is_symlink() || !blob_meta.file_type().is_file() {
        return Err(format!("原始附件不是普通文件：{}", material.filename));
    }
    let destination = workspace_abs.join(&material.filename);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(format!(
            "工作区中已存在同名文件 {}，拒绝覆盖",
            material.filename
        ));
    }

    let result = (|| -> Result<(), String> {
        let mut reader = File::open(&blob)
            .map_err(|err| format!("打开原始附件失败（{}）：{err}", material.filename))?;
        let mut writer = File::create(&destination)
            .map_err(|err| format!("创建工作区副本失败（{}）：{err}", material.filename))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
        let mut total: u64 = 0;
        loop {
            let n = reader
                .read(&mut buffer)
                .map_err(|err| format!("读取原始附件失败（{}）：{err}", material.filename))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            hasher.update(&buffer[..n]);
            writer
                .write_all(&buffer[..n])
                .map_err(|err| format!("写入工作区副本失败（{}）：{err}", material.filename))?;
        }
        writer
            .sync_all()
            .map_err(|err| format!("同步工作区副本失败（{}）：{err}", material.filename))?;
        let actual_sha = crate::util::hex_encode(&hasher.finalize());
        if actual_sha != material.sha256 {
            return Err(format!(
                "原始附件内容与记录不一致：{}（sha256 不匹配）",
                material.filename
            ));
        }
        if total != material.size {
            return Err(format!(
                "原始附件大小与记录不一致：{}（记录 {} 字节，实际 {} 字节）",
                material.filename, material.size, total
            ));
        }
        apply_copy_permissions(&blob_meta, &destination)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&destination);
    }
    result
}

// ---------------------------------------------------------------------------
// Reading workspace / material content
// ---------------------------------------------------------------------------

/// Resolve a regular file below the workspace, refusing absolute paths, `..`
/// and symlinks. `rel` may contain subdirectories.
pub(crate) fn resolve_file_under_workspace(
    workspace_abs: &Path,
    rel: &str,
) -> Result<PathBuf, String> {
    let comps =
        strict_rel_components(rel).map_err(|err| format!("目标文件路径不安全（{rel}）：{err}"))?;
    let workspace_canon =
        fs::canonicalize(workspace_abs).map_err(|err| format!("无法解析工作区目录：{err}"))?;
    let mut cur = workspace_abs.to_path_buf();
    for (idx, comp) in comps.iter().enumerate() {
        cur.push(comp);
        let is_last = idx + 1 == comps.len();
        let meta = fs::symlink_metadata(&cur).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                format!("工作区中不存在目标文件：{rel}")
            } else {
                format!("检查目标文件失败（{rel}）：{err}")
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(format!("目标文件路径包含符号链接，拒绝读取：{rel}"));
        }
        if is_last {
            if !meta.file_type().is_file() {
                return Err(format!("目标路径不是普通文件：{rel}"));
            }
        } else if !meta.file_type().is_dir() {
            return Err(format!("目标文件路径的父级不是目录：{rel}"));
        }
    }
    let canon =
        fs::canonicalize(&cur).map_err(|err| format!("解析目标文件失败（{rel}）：{err}"))?;
    if !canon.starts_with(&workspace_canon) {
        return Err(format!("目标文件越出工作区：{rel}"));
    }
    Ok(cur)
}

/// List regular files below the workspace as sorted relative paths. Symlinks
/// and special files are skipped; unreadable directories are ignored.
pub(crate) fn list_workspace_files(workspace_abs: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> =
        vec![(workspace_abs.to_path_buf(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth > 64 || files.len() >= MAX_LISTED_FILES {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                stack.push((entry.path(), rel, depth + 1));
            } else if file_type.is_file() {
                if files.len() >= MAX_LISTED_FILES {
                    break;
                }
                files.push(rel);
            }
        }
    }
    files.sort();
    files
}

/// Read the target file of a text analysis from the workspace.
pub(crate) fn read_workspace_text(workspace_abs: &Path, rel: &str) -> Result<String, String> {
    let path = resolve_file_under_workspace(workspace_abs, rel)?;
    let meta = fs::symlink_metadata(&path)
        .map_err(|err| format!("读取目标文件元数据失败（{rel}）：{err}"))?;
    if meta.len() > MAX_TEXT_FILE_BYTES {
        return Err(format!(
            "目标文件过大（{} 字节，超过 {} MiB 上限），无法进行文本分析：{rel}",
            meta.len(),
            MAX_TEXT_FILE_BYTES / (1024 * 1024)
        ));
    }
    let bytes = fs::read(&path).map_err(|err| format!("读取目标文件失败（{rel}）：{err}"))?;
    let bytes = strip_utf8_bom(bytes);
    String::from_utf8(bytes).map_err(|_| format!("目标文件不是有效的 UTF-8 文本：{rel}"))
}

fn strip_utf8_bom(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    bytes
}

/// Read a bounded byte prefix of a file.
pub(crate) fn read_prefix(path: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("读取文件元数据失败（{}）：{err}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!("不是普通文件：{}", path.display()));
    }
    let truncated = meta.len() > max_bytes as u64;
    let file =
        File::open(path).map_err(|err| format!("打开文件失败（{}）：{err}", path.display()))?;
    let mut reader = file.take(max_bytes as u64);
    let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| format!("读取文件失败（{}）：{err}", path.display()))?;
    Ok((bytes, truncated))
}

/// Decode a byte prefix as UTF-8, trimming an incomplete trailing character
/// when the read was truncated at the byte cap.
fn decode_utf8_prefix(bytes: &[u8], truncated: bool) -> Option<String> {
    let bytes = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    };
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.to_string());
    }
    if truncated {
        for cut in 1..=3 {
            if bytes.len() > cut {
                if let Ok(text) = std::str::from_utf8(&bytes[..bytes.len() - cut]) {
                    return Some(text.to_string());
                }
            }
        }
    }
    None
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|err| format!("打开文件失败（{}）：{err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|err| format!("读取文件失败（{}）：{err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(crate::util::hex_encode(&hasher.finalize()))
}

/// Verify that the workspace copy of `material.filename` has exactly the
/// content hash of the selected material version. Returns `Ok(false)` when the
/// file is missing, a symlink/non-regular, a different size or a different
/// hash.
fn workspace_matches_material(
    workspace_abs: &Path,
    material: &MaterialView,
) -> Result<bool, String> {
    if validate_material_filename(&material.filename).is_err() {
        return Ok(false);
    }
    let path = match resolve_file_under_workspace(workspace_abs, &material.filename) {
        Ok(path) => path,
        Err(_) => return Ok(false),
    };
    let meta = fs::symlink_metadata(&path)
        .map_err(|err| format!("读取工作区文件元数据失败（{}）：{err}", material.filename))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(false);
    }
    if meta.len() != material.size {
        return Ok(false);
    }
    Ok(file_sha256(&path)? == material.sha256)
}

fn read_blob_text_full(store: &Store, material: &MaterialView) -> Result<String, String> {
    let blob = material_blob_path(store, material)?;
    let meta = fs::symlink_metadata(&blob).map_err(|err| {
        format!(
            "所选材料版本 {}（sha256 {}）的只读原件不可用：{err}",
            material.filename,
            short_hash(&material.sha256)
        )
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "所选材料版本 {} 的只读原件不是普通文件",
            material.filename
        ));
    }
    if meta.len() > MAX_TEXT_FILE_BYTES {
        return Err(format!(
            "目标文件过大（{} 字节，超过 {} MiB 上限），无法进行文本分析：{}",
            meta.len(),
            MAX_TEXT_FILE_BYTES / (1024 * 1024),
            material.filename
        ));
    }
    let bytes = fs::read(&blob).map_err(|err| {
        format!(
            "读取所选材料版本 {} 的只读原件失败：{err}",
            material.filename
        )
    })?;
    let bytes = strip_utf8_bom(bytes);
    String::from_utf8(bytes)
        .map_err(|_| format!("目标文件不是有效的 UTF-8 文本：{}", material.filename))
}

/// Read the full text of a selected material version for `text_analysis`.
/// A workspace file is trusted only when its SHA-256 matches the selected
/// material version; otherwise the read-only blob for that exact version is
/// used (or the failure is explicit).
pub(crate) fn read_material_text_full(
    store: &Store,
    workspace_abs: &Path,
    material: &MaterialView,
) -> Result<String, String> {
    match workspace_matches_material(workspace_abs, material) {
        Ok(true) => read_workspace_text(workspace_abs, &material.filename),
        Ok(false) => read_blob_text_full(store, material).map_err(|err| {
            format!(
                "工作区文件 {} 与所选材料版本 {} 不一致，且无法读取该版本只读原件：{err}",
                material.filename,
                short_hash(&material.sha256)
            )
        }),
        Err(err) => read_blob_text_full(store, material).map_err(|blob_err| {
            format!(
                "校验工作区文件 {} 与所选材料版本失败（{err}），且无法读取只读原件：{blob_err}",
                material.filename
            )
        }),
    }
}

/// Read a bounded text prefix of a material for local matching / dialogue
/// context. The workspace copy is used only when its SHA-256 matches the
/// selected material version; otherwise the read-only blob for that version is
/// used.
///
/// Returns `Ok(None)` when the bytes are not valid UTF-8 (no text to use) and
/// `Err` when neither the workspace copy nor the blob could be read.
pub(crate) fn read_material_text(
    store: &Store,
    workspace_abs: &Path,
    material: &MaterialView,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    // 1. Workspace copy, only when it is the selected material version.
    let mut last_error: Option<String>;
    match workspace_matches_material(workspace_abs, material) {
        Ok(true) => match resolve_file_under_workspace(workspace_abs, &material.filename) {
            Ok(path) => match read_prefix(&path, max_bytes) {
                Ok((bytes, truncated)) => match decode_utf8_prefix(&bytes, truncated) {
                    Some(text) => return Ok(Some(text)),
                    None => {
                        last_error = Some(format!(
                            "工作区中的 {} 不是有效的 UTF-8 文本",
                            material.filename
                        ))
                    }
                },
                Err(err) => last_error = Some(err),
            },
            Err(err) => last_error = Some(err),
        },
        Ok(false) => {
            last_error = Some(format!(
                "工作区中的 {} 与所选材料版本 {} 不一致",
                material.filename,
                short_hash(&material.sha256)
            ));
        }
        Err(err) => last_error = Some(err),
    }

    // 2. Read-only original blob for the selected version.
    if let Ok(blob) = material_blob_path(store, material) {
        if let Ok(meta) = fs::symlink_metadata(&blob) {
            if !meta.file_type().is_symlink() && meta.file_type().is_file() {
                match read_prefix(&blob, max_bytes) {
                    Ok((bytes, truncated)) => {
                        if let Some(text) = decode_utf8_prefix(&bytes, truncated) {
                            return Ok(Some(text));
                        }
                        return Ok(None);
                    }
                    Err(err) => last_error = Some(err),
                }
            }
        }
    }

    match last_error {
        Some(err) => Err(err),
        None => Err(format!("无法读取材料 {} 的内容", material.filename)),
    }
}

/// Compute the text-analysis numbers for a given mode. Exposed for tests and
/// shared by the text handler.
pub(crate) fn analyze_text(
    mode: &str,
    filename: &str,
    text: &str,
) -> Result<(Vec<String>, String), String> {
    match mode {
        "lines" => {
            let lines = count_lines_preserving_trailing_newline(text);
            Ok((
                vec![format!("line_count={lines}")],
                format!("文件 {filename} 共 {lines} 行（保留末尾换行语义）。"),
            ))
        }
        "token_frequencies" => {
            let frequencies = token_frequencies(text);
            let total_tokens: u64 = frequencies.iter().map(|(_, count)| *count).sum();
            let distinct = crate::util::distinct_tokens(text).len();
            let distinct_lines = crate::util::distinct_nonempty_lines(text).len();
            let mut known = vec![
                format!("token_count={total_tokens}"),
                format!("distinct_tokens={distinct}"),
                format!("distinct_lines={distinct_lines}"),
            ];
            for (token, count) in &frequencies {
                known.push(format!("{token}={count}"));
            }
            let summary = if frequencies.is_empty() {
                format!(
                    "文件 {filename} 词频：无词元；共 {total_tokens} 个词元，不同内容 {distinct} 种（不同非空行 {distinct_lines} 行）。"
                )
            } else {
                let listed: Vec<String> = frequencies
                    .iter()
                    .take(12)
                    .map(|(token, count)| format!("{token} {count} 次"))
                    .collect();
                let more = if frequencies.len() > 12 {
                    format!("等 {} 种词元", frequencies.len())
                } else {
                    String::new()
                };
                format!(
                    "文件 {filename} 词频：{}{more}；共 {total_tokens} 个词元，不同内容 {distinct} 种（不同非空行 {distinct_lines} 行）。",
                    listed.join("、")
                )
            };
            Ok((known, summary))
        }
        "distinct" => {
            let distinct = crate::util::distinct_tokens(text).len();
            let distinct_lines = crate::util::distinct_nonempty_lines(text).len();
            Ok((
                vec![
                    format!("distinct_tokens={distinct}"),
                    format!("distinct_lines={distinct_lines}"),
                ],
                format!(
                    "文件 {filename} 共有 {distinct} 种不同词元，不同非空行 {distinct_lines} 行。"
                ),
            ))
        }
        other => Err(format!(
            "不支持的文本分析模式：{other}（支持 lines、token_frequencies、distinct）"
        )),
    }
}
