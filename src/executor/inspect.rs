//! Inspect task support: material metadata, probe attributes and printable
//! string extraction.
//!
//! Raw file contents are never copied into reports. Only bounded metadata,
//! probe attributes and a limited number of printable ASCII strings (candidates
//! first) are reported; the strings are also written to the attempt log so the
//! Observer can scan them for candidate patterns.
//!
//! Known-entry formatting note: every entry ends with a non-numeric suffix such
//! as `（属性记录 1）`. This keeps the Workflow mock's numeric `key=value`
//! parser from mistaking inspect metadata (size, entry counts, strings ending
//! in `=123`) for token-frequency facts.

use crate::types::MaterialView;
use crate::util::truncate_chars;
use std::collections::BTreeSet;

/// Minimum length of a printable run treated as a string.
pub(crate) const MIN_STRING_LEN: usize = 6;
/// Maximum characters kept from one printable run.
pub(crate) const MAX_STRING_LEN: usize = 200;
/// Maximum printable strings shown in a report.
pub(crate) const MAX_STRINGS_SHOWN: usize = 40;
/// Maximum bytes scanned for strings per material.
pub(crate) const MAX_SCAN_BYTES: usize = 8 * 1024 * 1024;
/// Maximum archive entries described in a report.
const MAX_ARCHIVE_ENTRIES: usize = 8;
/// Maximum unknown fields listed per material.
const MAX_UNKNOWN_FIELDS: usize = 20;
/// Maximum bytes collected per category while scanning.
const MAX_COLLECTED_PER_KIND: usize = 500;

/// Bytes loaded for one material, plus any caveat about where they came from.
#[derive(Clone, Debug)]
pub(crate) struct InspectBytes {
    pub bytes: Vec<u8>,
    /// True when only the first [`MAX_SCAN_BYTES`] of the file were read.
    pub truncated: bool,
    pub note: Option<String>,
}

/// The built report pieces for an inspect task.
#[derive(Clone, Debug, Default)]
pub(crate) struct InspectReport {
    pub known: Vec<String>,
    pub unknown: Vec<String>,
    pub errors: Vec<String>,
    pub material_count: usize,
    pub strings_shown: usize,
    pub strings_found: usize,
    pub summary: String,
}

fn clean_field(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    truncate_chars(out.trim(), max_chars)
}

fn clean_short(raw: &str, max_chars: usize) -> String {
    truncate_chars(&clean_field(raw, max_chars), max_chars)
}

/// Extract printable ASCII runs of at least [`MIN_STRING_LEN`] bytes.
///
/// Returns `(selected, found_count)` where `selected` contains candidate-like
/// runs (`{...}` present) first, then other runs, bounded by
/// [`MAX_STRINGS_SHOWN`]. Every selected string is at most [`MAX_STRING_LEN`]
/// characters.
pub(crate) fn extract_printable_strings(bytes: &[u8]) -> (Vec<String>, usize) {
    let mut candidates: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    let mut found: usize = 0;
    let mut run_start: Option<usize> = None;

    let mut flush = |start: usize, end: usize| {
        let len = end - start;
        if len < MIN_STRING_LEN {
            return;
        }
        found = found.saturating_add(1);
        let raw = &bytes[start..end];
        let text: String = raw
            .iter()
            .take(MAX_STRING_LEN)
            .map(|b| *b as char)
            .collect();
        let is_candidate = text.contains('{') && text.contains('}');
        if is_candidate {
            if candidates.len() < MAX_COLLECTED_PER_KIND {
                candidates.push(text);
            }
        } else if others.len() < MAX_COLLECTED_PER_KIND {
            others.push(text);
        }
    };

    for (idx, byte) in bytes.iter().enumerate() {
        let printable = (0x20..=0x7e).contains(byte);
        match (printable, run_start) {
            (true, None) => run_start = Some(idx),
            (false, Some(start)) => {
                flush(start, idx);
                run_start = None;
            }
            _ => {}
        }
    }
    if let Some(start) = run_start {
        flush(start, bytes.len());
    }

    let mut selected: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for text in candidates.iter().chain(others.iter()) {
        if selected.len() >= MAX_STRINGS_SHOWN {
            break;
        }
        if seen.insert(text.clone()) {
            selected.push(text.clone());
        }
    }
    (selected, found)
}

fn probe_entries(material: &MaterialView, record_no: usize) -> Vec<String> {
    let filename = clean_short(&material.filename, 120);
    let probe = &material.probe;
    let mut out = Vec::new();
    if let Some(text) = &probe.text {
        out.push(format!(
            "材料 {filename} 文本属性：行数={}，字符数={}，词数={}，UTF-8={}，可打印比例={:.3}（属性记录 {record_no}）",
            text.line_count, text.char_count, text.word_count, text.utf8, text.printable_ratio
        ));
    }
    if let Some(elf) = &probe.elf {
        out.push(format!(
            "材料 {filename} ELF 属性：类别={}，字节序={}，类型={}，架构={}，入口=0x{:x}，stripped={:?}（属性记录 {record_no}）",
            clean_short(&elf.class, 40),
            clean_short(&elf.endianness, 20),
            clean_short(&elf.elf_type, 40),
            clean_short(&elf.machine, 40),
            elf.entry,
            elf.stripped
        ));
    }
    if let Some(archive) = &probe.archive {
        let entries: Vec<String> = archive
            .entries
            .iter()
            .take(MAX_ARCHIVE_ENTRIES)
            .map(|e| {
                format!(
                    "{}({})",
                    clean_short(&e.name, 80),
                    e.uncompressed_size
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "?".into())
                )
            })
            .collect();
        let more = if archive.entries.len() > MAX_ARCHIVE_ENTRIES {
            format!(" 等 {} 项", archive.entries.len())
        } else {
            String::new()
        };
        out.push(format!(
            "材料 {filename} 归档属性：格式={}，条目数={}，列表截断={}，加密={:?}，条目=[{}{more}]（属性记录 {record_no}）",
            clean_short(&archive.format, 40),
            archive.entry_count,
            archive.truncated,
            archive.encrypted,
            entries.join("、")
        ));
    }
    if let Some(pdf) = &probe.pdf {
        out.push(format!(
            "材料 {filename} PDF 属性：头={}，加密={:?}，页数={:?}（属性记录 {record_no}）",
            clean_short(&pdf.header, 40),
            pdf.encrypted,
            pdf.page_count
        ));
    }
    if let Some(image) = &probe.image {
        out.push(format!(
            "材料 {filename} 图像属性：格式={}，宽={:?}，高={:?}（属性记录 {record_no}）",
            clean_short(&image.format, 40),
            image.width,
            image.height
        ));
    }
    if let Some(interaction) = &probe.interaction {
        let provided: Vec<String> = interaction
            .provided_info
            .iter()
            .take(10)
            .map(|v| clean_short(v, 80))
            .collect();
        out.push(format!(
            "材料 {filename} 交互属性：目标={}，提供信息=[{}]（属性记录 {record_no}）",
            clean_short(&interaction.target, 120),
            provided.join("、")
        ));
    }
    for note in probe.notes.iter().take(5) {
        out.push(format!(
            "材料 {filename} 备注：{}（属性记录 {record_no}）",
            clean_short(note, 200)
        ));
    }
    out
}

/// Build the inspect report from target materials and a byte loader.
///
/// The loader is called once per material and may fail; failures are collected
/// in `errors` while metadata for the remaining materials is still reported.
pub(crate) fn build_inspect_report<F>(materials: &[MaterialView], mut loader: F) -> InspectReport
where
    F: FnMut(&MaterialView) -> Result<InspectBytes, String>,
{
    let mut report = InspectReport {
        material_count: materials.len(),
        ..Default::default()
    };
    let mut material_labels: Vec<String> = Vec::new();
    let mut unknown_field_count = 0usize;

    for (idx, material) in materials.iter().enumerate() {
        let record_no = idx + 1;
        let filename = clean_short(&material.filename, 120);
        material_labels.push(format!("{filename}（{}）", material.kind.as_str()));

        let mut metadata = format!(
            "材料 {filename}：material_id={}，kind={}，mime={}，sha256={}，size={}，version_no={}",
            clean_short(&material.id, 120),
            material.kind.as_str(),
            clean_short(&material.mime, 80),
            clean_short(&material.sha256, 80),
            material.size,
            material.version_no
        );
        if let Some(encoding) = &material.encoding {
            metadata.push_str(&format!("，encoding={}", clean_short(encoding, 40)));
        }
        if let Some(ext) = &material.probe.extension {
            metadata.push_str(&format!("，extension={}", clean_short(ext, 20)));
        }
        metadata.push_str(&format!("（材料记录 {record_no}）"));
        report.known.push(metadata);
        report.known.extend(probe_entries(material, record_no));

        for field in material
            .probe
            .unknown_fields
            .iter()
            .take(MAX_UNKNOWN_FIELDS)
        {
            unknown_field_count += 1;
            report.unknown.push(format!(
                "材料 {filename} 未知字段：{}（待确认）",
                clean_short(field, 120)
            ));
        }
        if material.probe.unknown_fields.len() > MAX_UNKNOWN_FIELDS {
            report.unknown.push(format!(
                "材料 {filename} 还有 {} 个未知字段未列出",
                material.probe.unknown_fields.len() - MAX_UNKNOWN_FIELDS
            ));
        }

        match loader(material) {
            Ok(loaded) => {
                if let Some(note) = loaded.note {
                    report.unknown.push(format!(
                        "材料 {filename}：{}（检查记录 {record_no}）",
                        clean_short(&note, 200)
                    ));
                }
                if loaded.truncated {
                    report.unknown.push(format!(
                        "材料 {filename}：文件较大，仅扫描前 {} MiB 提取可打印字符串",
                        MAX_SCAN_BYTES / (1024 * 1024)
                    ));
                }
                let (strings, found) = extract_printable_strings(&loaded.bytes);
                report.strings_found = report.strings_found.saturating_add(found);
                report.strings_shown += strings.len();
                if found > strings.len() {
                    report.unknown.push(format!(
                        "材料 {filename}：共发现 {found} 条可打印字符串，仅展示前 {} 条",
                        strings.len()
                    ));
                }
                for (k, value) in strings.iter().enumerate() {
                    report.known.push(format!(
                        "材料 {filename} 可打印字符串（长度 {}）：{value}（字符串 {}）",
                        value.chars().count(),
                        k + 1
                    ));
                }
            }
            Err(err) => {
                let err = clean_short(&err, 200);
                report.errors.push(format!("{filename}：{err}"));
                report.unknown.push(format!(
                    "材料 {filename} 内容未能读取：{err}（检查记录 {record_no}）"
                ));
            }
        }
    }

    let base = if materials.is_empty() {
        "没有可检查的材料。".to_string()
    } else {
        format!(
            "共检查 {} 份材料：{}；提取可打印字符串 {} 条（展示 {} 条）。",
            report.material_count,
            material_labels.join("、"),
            report.strings_found,
            report.strings_shown
        )
    };
    report.summary = if unknown_field_count > 0 || !report.unknown.is_empty() {
        format!("{base} 有 {} 项未知信息需人工确认。", report.unknown.len())
    } else {
        base
    };
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MaterialKind, ProbeResult, TextProbe};

    fn material_with_probe(id: &str, filename: &str, probe: ProbeResult) -> MaterialView {
        MaterialView {
            id: id.to_string(),
            problem_id: "p1".to_string(),
            version_no: 1,
            filename: filename.to_string(),
            sha256: "a".repeat(64),
            size: 123,
            kind: MaterialKind::Binary,
            mime: "application/octet-stream".to_string(),
            encoding: None,
            share_allowed: false,
            probe,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn extracts_printable_strings_and_prioritizes_candidates() {
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(
            b"\x7fELF\x00normal-string-here\x00\x01\x02flag{inspect_candidate}\x00tiny\x00",
        );
        bytes.extend_from_slice(b"a".repeat(300).as_slice());
        let (selected, found) = extract_printable_strings(&bytes);
        assert!(found >= 3);
        // Candidate-like strings come first even when later in the file.
        assert_first_is_candidate(&selected);
        assert!(selected.iter().any(|s| s == "flag{inspect_candidate}"));
        assert!(selected.iter().any(|s| s == "normal-string-here"));
        assert!(selected.iter().all(|s| s.chars().count() <= MAX_STRING_LEN));
        assert!(selected.iter().all(|s| !s.contains('\0')));
    }

    fn assert_first_is_candidate(selected: &[String]) {
        assert!(
            selected[0].contains('{') || selected.len() == 1,
            "candidate should be first: {selected:?}"
        );
    }

    #[test]
    fn string_count_and_length_are_bounded() {
        let mut bytes = Vec::new();
        for i in 0..200 {
            bytes.extend_from_slice(format!("string-number-{i:03}\x00").as_bytes());
        }
        let (selected, found) = extract_printable_strings(&bytes);
        assert_eq!(selected.len(), MAX_STRINGS_SHOWN);
        assert_eq!(found, 200);
        assert!(selected.iter().all(|s| s.chars().count() <= MAX_STRING_LEN));
    }

    #[test]
    fn inspect_report_includes_metadata_probe_unknown_and_strings() {
        let probe = ProbeResult {
            material_version_id: "m1".into(),
            filename: "sample.bin".into(),
            size: 123,
            sha256: "a".repeat(64),
            kind: MaterialKind::Binary,
            mime: "application/octet-stream".into(),
            extension: Some("bin".into()),
            text: Some(TextProbe {
                line_count: 2,
                char_count: 10,
                word_count: 3,
                utf8: false,
                printable_ratio: 0.5,
            }),
            unknown_fields: vec!["packer".into(), "compiler".into()],
            ..Default::default()
        };
        let mat = material_with_probe("m1", "sample.bin", probe);
        let bytes = b"\x7fELF\x00hidden flag{from_binary} and other text\x00".to_vec();
        let report = build_inspect_report(std::slice::from_ref(&mat), |_m| {
            Ok(InspectBytes {
                bytes: bytes.clone(),
                truncated: false,
                note: None,
            })
        });
        assert!(report.errors.is_empty());
        assert_eq!(report.material_count, 1);
        let known = report.known.join("\n");
        assert!(known.contains("material_id=m1"));
        assert!(known.contains("kind=binary"));
        assert!(known.contains("sha256=aaaa"));
        assert!(known.contains("size=123"));
        assert!(known.contains("文本属性"));
        assert!(known.contains("flag{from_binary}"));
        // Entries are protected from numeric key=value parsing.
        for entry in &report.known {
            let Some((_, value)) = entry.rsplit_once('=') else {
                continue;
            };
            assert!(
                value.parse::<i64>().is_err(),
                "known entry must not end in a bare number: {entry}"
            );
        }
        let unknown = report.unknown.join("\n");
        assert!(unknown.contains("packer"));
        assert!(unknown.contains("compiler"));
        assert!(unknown.contains("未知字段"));
        assert!(report.summary.contains("共检查 1 份材料"));
    }

    #[test]
    fn inspect_report_collects_loader_errors_and_keeps_metadata() {
        let probe = ProbeResult::default();
        let mat = material_with_probe("m1", "broken.bin", probe);
        let report = build_inspect_report(&[mat], |_m| Err("blob 缺失".to_string()));
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("blob 缺失"));
        assert!(!report.known.is_empty());
        assert!(report.unknown.iter().any(|u| u.contains("内容未能读取")));
    }

    #[test]
    fn truncation_is_noted_in_unknown() {
        let probe = ProbeResult::default();
        let mat = material_with_probe("m1", "big.bin", probe);
        let report = build_inspect_report(&[mat], |_m| {
            Ok(InspectBytes {
                bytes: b"some strings here".to_vec(),
                truncated: true,
                note: Some("已从只读原件读取".into()),
            })
        });
        assert!(report
            .unknown
            .iter()
            .any(|u| u.contains("已从只读原件读取")));
        assert!(report.unknown.iter().any(|u| u.contains("仅扫描前")));
    }
}
