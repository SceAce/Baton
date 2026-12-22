//! P — Probe module.
//!
//! Classifies uploaded material (extension + magic bytes) and extracts bounded,
//! static metadata for text, ELF, archive/ZIP, PDF, image and other binary
//! materials. Probing is pure computation: no network, no external commands, no
//! execution, no decompression and no extraction. Fields that cannot be
//! determined reliably are reported in [`ProbeResult::unknown_fields`] instead
//! of being guessed.

pub mod model;
mod parsers;

pub use model::{
    analyze_material, analyze_remote, parse_probe_analysis, MaterialProbeRequest, ModelProbeResult,
    ProbeAnalysis, ProbeObservation, RemoteProbeRequest,
};

use crate::types::{
    ArchiveProbe, FileReject, InteractionProbe, MaterialKind, ProbeResult, TextProbe,
};
use crate::util;
use parsers::{
    archive_format_from_extension, decode_text, parse_elf, parse_image, parse_pdf, parse_zip,
    sniff_magic,
};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct ClassifiedFile {
    pub filename: String,
    pub kind: MaterialKind,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

pub struct ProbeInput<'a> {
    pub material_id: &'a str,
    pub filename: &'a str,
    pub kind: MaterialKind,
    pub mime: &'a str,
    pub bytes: &'a [u8],
    pub target: Option<&'a str>,
    pub provided_info: Vec<String>,
}

/// Bounded probe input for large attachments that are not loaded fully into
/// memory. `head` is a limited prefix used for magic/metadata inspection; the
/// real total size and streaming SHA-256 are supplied by the caller.
pub struct LargeProbeInput<'a> {
    pub material_id: &'a str,
    pub filename: &'a str,
    pub kind: MaterialKind,
    pub mime: &'a str,
    pub head: &'a [u8],
    pub size: u64,
    pub sha256: &'a str,
    pub target: Option<&'a str>,
    pub provided_info: Vec<String>,
}

// ---------------------------------------------------------------------------
// Extension table
// ---------------------------------------------------------------------------

struct ExtSpec {
    ext: &'static str,
    kind: MaterialKind,
    mime: &'static str,
}

use MaterialKind::{Archive, Binary, Document, Elf, Image, Other, Pdf, Text};

const EXT_SPECS: &[ExtSpec] = &[
    // Text / source / configuration / keys.
    ExtSpec {
        ext: "txt",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "text",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "md",
        kind: Text,
        mime: "text/markdown",
    },
    ExtSpec {
        ext: "markdown",
        kind: Text,
        mime: "text/markdown",
    },
    ExtSpec {
        ext: "log",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "csv",
        kind: Text,
        mime: "text/csv",
    },
    ExtSpec {
        ext: "tsv",
        kind: Text,
        mime: "text/tab-separated-values",
    },
    ExtSpec {
        ext: "json",
        kind: Text,
        mime: "application/json",
    },
    ExtSpec {
        ext: "xml",
        kind: Text,
        mime: "application/xml",
    },
    ExtSpec {
        ext: "yaml",
        kind: Text,
        mime: "application/yaml",
    },
    ExtSpec {
        ext: "yml",
        kind: Text,
        mime: "application/yaml",
    },
    ExtSpec {
        ext: "html",
        kind: Text,
        mime: "text/html",
    },
    ExtSpec {
        ext: "htm",
        kind: Text,
        mime: "text/html",
    },
    ExtSpec {
        ext: "py",
        kind: Text,
        mime: "text/x-python",
    },
    ExtSpec {
        ext: "c",
        kind: Text,
        mime: "text/x-c",
    },
    ExtSpec {
        ext: "h",
        kind: Text,
        mime: "text/x-c",
    },
    ExtSpec {
        ext: "cc",
        kind: Text,
        mime: "text/x-c++",
    },
    ExtSpec {
        ext: "cpp",
        kind: Text,
        mime: "text/x-c++",
    },
    ExtSpec {
        ext: "hpp",
        kind: Text,
        mime: "text/x-c++",
    },
    ExtSpec {
        ext: "java",
        kind: Text,
        mime: "text/x-java",
    },
    ExtSpec {
        ext: "js",
        kind: Text,
        mime: "text/javascript",
    },
    ExtSpec {
        ext: "mjs",
        kind: Text,
        mime: "text/javascript",
    },
    ExtSpec {
        ext: "cjs",
        kind: Text,
        mime: "text/javascript",
    },
    ExtSpec {
        ext: "jsx",
        kind: Text,
        mime: "text/jsx",
    },
    ExtSpec {
        ext: "ts",
        kind: Text,
        mime: "text/typescript",
    },
    ExtSpec {
        ext: "tsx",
        kind: Text,
        mime: "text/tsx",
    },
    ExtSpec {
        ext: "sh",
        kind: Text,
        mime: "application/x-sh",
    },
    ExtSpec {
        ext: "bash",
        kind: Text,
        mime: "application/x-sh",
    },
    ExtSpec {
        ext: "rb",
        kind: Text,
        mime: "text/x-ruby",
    },
    ExtSpec {
        ext: "go",
        kind: Text,
        mime: "text/x-go",
    },
    ExtSpec {
        ext: "rs",
        kind: Text,
        mime: "text/x-rust",
    },
    ExtSpec {
        ext: "php",
        kind: Text,
        mime: "application/x-httpd-php",
    },
    ExtSpec {
        ext: "sql",
        kind: Text,
        mime: "application/sql",
    },
    ExtSpec {
        ext: "ini",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "conf",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "cfg",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "toml",
        kind: Text,
        mime: "application/toml",
    },
    ExtSpec {
        ext: "bat",
        kind: Text,
        mime: "text/x-bat",
    },
    ExtSpec {
        ext: "ps1",
        kind: Text,
        mime: "text/x-powershell",
    },
    ExtSpec {
        ext: "asm",
        kind: Text,
        mime: "text/x-asm",
    },
    ExtSpec {
        ext: "s",
        kind: Text,
        mime: "text/x-asm",
    },
    ExtSpec {
        ext: "lst",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "pem",
        kind: Text,
        mime: "application/x-pem-file",
    },
    ExtSpec {
        ext: "pub",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "cs",
        kind: Text,
        mime: "text/x-csharp",
    },
    ExtSpec {
        ext: "lua",
        kind: Text,
        mime: "text/x-lua",
    },
    ExtSpec {
        ext: "pl",
        kind: Text,
        mime: "text/x-perl",
    },
    ExtSpec {
        ext: "swift",
        kind: Text,
        mime: "text/x-swift",
    },
    ExtSpec {
        ext: "kt",
        kind: Text,
        mime: "text/x-kotlin",
    },
    ExtSpec {
        ext: "scala",
        kind: Text,
        mime: "text/x-scala",
    },
    ExtSpec {
        ext: "vb",
        kind: Text,
        mime: "text/x-vb",
    },
    ExtSpec {
        ext: "properties",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "tex",
        kind: Text,
        mime: "application/x-tex",
    },
    ExtSpec {
        ext: "rst",
        kind: Text,
        mime: "text/x-rst",
    },
    // Executables / binaries.
    ExtSpec {
        ext: "elf",
        kind: Elf,
        mime: "application/x-elf",
    },
    ExtSpec {
        ext: "so",
        kind: Elf,
        mime: "application/x-sharedlib",
    },
    ExtSpec {
        ext: "bin",
        kind: Binary,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "exe",
        kind: Binary,
        mime: "application/vnd.microsoft.portable-executable",
    },
    ExtSpec {
        ext: "dll",
        kind: Binary,
        mime: "application/vnd.microsoft.portable-executable",
    },
    ExtSpec {
        ext: "o",
        kind: Binary,
        mime: "application/x-object",
    },
    ExtSpec {
        ext: "class",
        kind: Binary,
        mime: "application/java-vm",
    },
    ExtSpec {
        ext: "wasm",
        kind: Binary,
        mime: "application/wasm",
    },
    ExtSpec {
        ext: "dex",
        kind: Binary,
        mime: "application/vnd.android.dex",
    },
    // Archives and packages.
    ExtSpec {
        ext: "zip",
        kind: Archive,
        mime: "application/zip",
    },
    ExtSpec {
        ext: "tar",
        kind: Archive,
        mime: "application/x-tar",
    },
    ExtSpec {
        ext: "gz",
        kind: Archive,
        mime: "application/gzip",
    },
    ExtSpec {
        ext: "tgz",
        kind: Archive,
        mime: "application/gzip",
    },
    ExtSpec {
        ext: "bz2",
        kind: Archive,
        mime: "application/x-bzip2",
    },
    ExtSpec {
        ext: "xz",
        kind: Archive,
        mime: "application/x-xz",
    },
    ExtSpec {
        ext: "7z",
        kind: Archive,
        mime: "application/x-7z-compressed",
    },
    ExtSpec {
        ext: "rar",
        kind: Archive,
        mime: "application/vnd.rar",
    },
    ExtSpec {
        ext: "apk",
        kind: Archive,
        mime: "application/vnd.android.package-archive",
    },
    ExtSpec {
        ext: "jar",
        kind: Archive,
        mime: "application/java-archive",
    },
    ExtSpec {
        ext: "deb",
        kind: Archive,
        mime: "application/vnd.debian.binary-package",
    },
    ExtSpec {
        ext: "rpm",
        kind: Archive,
        mime: "application/x-rpm",
    },
    // Images.
    ExtSpec {
        ext: "png",
        kind: Image,
        mime: "image/png",
    },
    ExtSpec {
        ext: "jpg",
        kind: Image,
        mime: "image/jpeg",
    },
    ExtSpec {
        ext: "jpeg",
        kind: Image,
        mime: "image/jpeg",
    },
    ExtSpec {
        ext: "gif",
        kind: Image,
        mime: "image/gif",
    },
    ExtSpec {
        ext: "bmp",
        kind: Image,
        mime: "image/bmp",
    },
    ExtSpec {
        ext: "webp",
        kind: Image,
        mime: "image/webp",
    },
    ExtSpec {
        ext: "ico",
        kind: Image,
        mime: "image/x-icon",
    },
    ExtSpec {
        ext: "tif",
        kind: Image,
        mime: "image/tiff",
    },
    ExtSpec {
        ext: "tiff",
        kind: Image,
        mime: "image/tiff",
    },
    ExtSpec {
        ext: "svg",
        kind: Image,
        mime: "image/svg+xml",
    },
    // Documents.
    ExtSpec {
        ext: "pdf",
        kind: Pdf,
        mime: "application/pdf",
    },
    ExtSpec {
        ext: "doc",
        kind: Document,
        mime: "application/msword",
    },
    ExtSpec {
        ext: "docx",
        kind: Document,
        mime: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    },
    ExtSpec {
        ext: "docm",
        kind: Document,
        mime: "application/vnd.ms-word.document.macroenabled.12",
    },
    ExtSpec {
        ext: "xls",
        kind: Document,
        mime: "application/vnd.ms-excel",
    },
    ExtSpec {
        ext: "xlsx",
        kind: Document,
        mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    },
    ExtSpec {
        ext: "xlsm",
        kind: Document,
        mime: "application/vnd.ms-excel.sheet.macroenabled.12",
    },
    ExtSpec {
        ext: "ppt",
        kind: Document,
        mime: "application/vnd.ms-powerpoint",
    },
    ExtSpec {
        ext: "pptx",
        kind: Document,
        mime: "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    },
    ExtSpec {
        ext: "pptm",
        kind: Document,
        mime: "application/vnd.ms-powerpoint.presentation.macroenabled.12",
    },
    ExtSpec {
        ext: "rtf",
        kind: Document,
        mime: "application/rtf",
    },
    ExtSpec {
        ext: "odt",
        kind: Document,
        mime: "application/vnd.oasis.opendocument.text",
    },
    ExtSpec {
        ext: "ods",
        kind: Document,
        mime: "application/vnd.oasis.opendocument.spreadsheet",
    },
    ExtSpec {
        ext: "odp",
        kind: Document,
        mime: "application/vnd.oasis.opendocument.presentation",
    },
    // Traffic captures and other common CTF artifacts.
    ExtSpec {
        ext: "pcap",
        kind: Other,
        mime: "application/vnd.tcpdump.pcap",
    },
    ExtSpec {
        ext: "pcapng",
        kind: Other,
        mime: "application/x-pcapng",
    },
    ExtSpec {
        ext: "cap",
        kind: Other,
        mime: "application/vnd.tcpdump.pcap",
    },
    ExtSpec {
        ext: "pyc",
        kind: Other,
        mime: "application/x-python-code",
    },
    ExtSpec {
        ext: "db",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "sqlite",
        kind: Other,
        mime: "application/vnd.sqlite3",
    },
    ExtSpec {
        ext: "sqlite3",
        kind: Other,
        mime: "application/vnd.sqlite3",
    },
    ExtSpec {
        ext: "dmp",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "mem",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "vmem",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "raw",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "img",
        kind: Other,
        mime: "application/octet-stream",
    },
    ExtSpec {
        ext: "iso",
        kind: Other,
        mime: "application/x-iso9660-image",
    },
    ExtSpec {
        ext: "rom",
        kind: Other,
        mime: "application/octet-stream",
    },
    // Virtual machine images and descriptors (misc / VM challenges).
    ExtSpec {
        ext: "vmdk",
        kind: Other,
        mime: "application/x-vmdk",
    },
    ExtSpec {
        ext: "vdi",
        kind: Other,
        mime: "application/x-vdi",
    },
    ExtSpec {
        ext: "vhd",
        kind: Other,
        mime: "application/x-vhd",
    },
    ExtSpec {
        ext: "vhdx",
        kind: Other,
        mime: "application/x-vhdx",
    },
    ExtSpec {
        ext: "qcow",
        kind: Other,
        mime: "application/x-qcow",
    },
    ExtSpec {
        ext: "qcow2",
        kind: Other,
        mime: "application/x-qcow2",
    },
    ExtSpec {
        ext: "ova",
        kind: Archive,
        mime: "application/x-virtualbox-ova",
    },
    ExtSpec {
        ext: "ovf",
        kind: Text,
        mime: "application/xml",
    },
    ExtSpec {
        ext: "vbox",
        kind: Text,
        mime: "application/xml",
    },
    ExtSpec {
        ext: "vmsd",
        kind: Text,
        mime: "text/plain",
    },
    ExtSpec {
        ext: "vmsn",
        kind: Other,
        mime: "application/octet-stream",
    },
];

fn lookup_extension(extension: &str) -> Option<&'static ExtSpec> {
    EXT_SPECS.iter().find(|spec| spec.ext == extension)
}

/// Sorted, deduplicated list of accepted filename extensions. This is the same
/// table [`classify_file`] uses, so the capability advertisement cannot drift
/// from the accepted set.
pub fn supported_extensions() -> Vec<String> {
    static CACHE: OnceLock<Vec<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut extensions: Vec<String> =
                EXT_SPECS.iter().map(|spec| spec.ext.to_string()).collect();
            extensions.sort();
            extensions.dedup();
            extensions
        })
        .clone()
}

/// Lowercase extension without the dot. Hidden dotfiles such as `.bashrc` and
/// names ending in a dot have no extension.
fn extension_of(filename: &str) -> Option<String> {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let dot = base.rfind('.')?;
    if dot == 0 {
        return None;
    }
    let extension = &base[dot + 1..];
    if extension.is_empty() {
        None
    } else {
        Some(extension.to_ascii_lowercase())
    }
}

fn unknown_format_error(filename: &str, extension: Option<&str>) -> FileReject {
    let hint = match extension {
        Some(ext) => format!("扩展名 .{ext}"),
        None => "无扩展名".to_string(),
    };
    FileReject::new(
        "unknown_format",
        format!(
            "不支持的附件格式：文件“{filename}”（{hint}）的扩展名与文件内容均未匹配已知类型。支持的类型包括：文本/源码（txt、md、py、c、json 等）、二进制/可执行（bin、exe、elf、so、wasm 等）、压缩包（zip、tar、gz、7z、rar 等）、图片（png、jpg、gif、bmp、webp 等）、PDF 与文档（pdf、doc、docx、xls、xlsx、ppt、pptx 等）、流量捕获（pcap、pcapng 等）。可接受的完整扩展名列表见 supported_extensions()。"
        ),
    )
}

/// Classification metadata without loading the whole payload into memory.
#[derive(Clone, Debug)]
pub struct ClassifiedMeta {
    pub filename: String,
    pub kind: MaterialKind,
    pub mime: String,
}

/// Classify an upload using a bounded header and the real total size.
///
/// `max_bytes == 0` means no per-file size limit. `head` normally contains the
/// full payload for small files and up to a bounded prefix for large files.
pub fn classify_metadata(
    filename: &str,
    head: &[u8],
    total_size: u64,
    max_bytes: usize,
) -> Result<ClassifiedMeta, FileReject> {
    let filename = util::normalize_filename(filename)
        .map_err(|message| FileReject::new("invalid_filename", message))?;
    if total_size == 0 {
        return Err(FileReject::new("empty_file", "不能上传空文件"));
    }
    if max_bytes > 0 && total_size > max_bytes as u64 {
        return Err(FileReject::new(
            "file_too_large",
            format!(
                "文件过大：{} 字节超过上传限制 {} 字节（最多 {}）",
                total_size,
                max_bytes,
                util::human_bytes(max_bytes as u64)
            ),
        ));
    }

    let extension = extension_of(&filename);
    let spec = extension.as_deref().and_then(lookup_extension);
    let magic = sniff_magic(head);
    let truncated = total_size > head.len() as u64;

    let (kind, mime) = match spec {
        Some(spec) if spec.kind == Text => match magic {
            // A binary payload hidden under a text extension is classified by
            // its magic (ELF/PNG/ZIP/PDF/PE/...); `.xyz`-style plain text has
            // no magic and stays Text.
            Some(magic) => (magic.kind, magic.mime),
            None => {
                if parsers::looks_like_text_prefix(head, truncated) || parsers::has_text_bom(head) {
                    (Text, spec.mime)
                } else {
                    // Binary data with no recognizable magic: keep it uploadable
                    // as a binary material instead of pretending it is text.
                    (Binary, "application/octet-stream")
                }
            }
        },
        Some(spec) if spec.kind == Binary => match magic {
            Some(magic)
                if matches!(
                    magic.kind,
                    MaterialKind::Elf
                        | MaterialKind::Archive
                        | MaterialKind::Image
                        | MaterialKind::Pdf
                ) =>
            {
                (magic.kind, magic.mime)
            }
            _ => (spec.kind, spec.mime),
        },
        Some(spec) => (spec.kind, spec.mime),
        None => match magic {
            Some(magic) => (magic.kind, magic.mime),
            None => return Err(unknown_format_error(&filename, extension.as_deref())),
        },
    };

    Ok(ClassifiedMeta {
        filename,
        kind,
        mime: mime.to_string(),
    })
}

/// Validate an upload and classify it by extension and magic bytes.
///
/// * Unknown / missing extensions fall back to magic sniffing; plain text with
///   an unknown extension (e.g. `.xyz`) is rejected with `unknown_format`.
/// * Text-like extensions containing binary payloads are refined to the magic
///   kind (or `Binary`); binary extensions carrying ELF/archive/image/PDF magic
///   are refined to that kind as well (e.g. `challenge.bin` that is really ELF).
/// * The original bytes are never modified; `bytes` is copied into the result
///   together with its SHA-256. `max_bytes == 0` means no size limit.
pub fn classify_file(
    filename: &str,
    bytes: &[u8],
    max_bytes: usize,
) -> Result<ClassifiedFile, FileReject> {
    let meta = classify_metadata(filename, bytes, bytes.len() as u64, max_bytes)?;
    Ok(ClassifiedFile {
        filename: meta.filename,
        kind: meta.kind,
        mime: meta.mime,
        bytes: bytes.to_vec(),
        sha256: util::sha256_hex(bytes),
    })
}

// ---------------------------------------------------------------------------
// Probing
// ---------------------------------------------------------------------------

fn default_mime(kind: MaterialKind, extension: Option<&str>, bytes: &[u8]) -> String {
    if let Some(extension) = extension {
        if let Some(spec) = lookup_extension(extension) {
            return spec.mime.to_string();
        }
    }
    if let Some(magic) = sniff_magic(bytes) {
        return magic.mime.to_string();
    }
    match kind {
        Text => "text/plain",
        Elf => "application/x-elf",
        Pdf => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_string()
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen = std::collections::BTreeSet::new();
    items.retain(|item| seen.insert(item.clone()));
}

fn fill_text(result: &mut ProbeResult, bytes: &[u8]) {
    match decode_text(bytes) {
        Ok(decoded) => {
            let encoding = decoded.encoding;
            let text = decoded.text;
            result.encoding = Some(encoding.to_string());
            if encoding == "utf-8-bom" {
                result
                    .notes
                    .push("检测到 UTF-8 BOM，统计时已移除 BOM".into());
            } else if encoding.starts_with("utf-16") {
                result.notes.push(format!(
                    "按 {} BOM 解码 UTF-16 文本",
                    encoding.to_ascii_uppercase()
                ));
            }
            if text.contains('\0') {
                result
                    .notes
                    .push("文本中包含 NUL 字符，可能为伪装成文本的二进制数据".into());
            }
            let utf8 = matches!(encoding, "ascii" | "utf-8" | "utf-8-bom");
            result.text = Some(TextProbe {
                line_count: util::count_lines_preserving_trailing_newline(&text),
                char_count: text.chars().count() as u64,
                word_count: text.split_whitespace().count() as u64,
                utf8,
                printable_ratio: util::printable_ratio(&text),
            });
        }
        Err(reason) => {
            result.encoding = None;
            result.text = None;
            result.unknown_fields.push("encoding".into());
            result.unknown_fields.push("text".into());
            result.notes.push(format!(
                "无法可靠解码文本（{reason}）；未统计行数/词频等文本特征，编码保留为未知"
            ));
        }
    }
}

fn fill_elf(result: &mut ProbeResult, bytes: &[u8]) {
    match parse_elf(bytes) {
        Some(parsed) => {
            result.elf = Some(parsed.probe);
            result.unknown_fields.extend(parsed.unknown_fields);
            result.notes.extend(parsed.notes);
        }
        None => {
            result.unknown_fields.extend(
                [
                    "class",
                    "endianness",
                    "elf_type",
                    "machine",
                    "entry",
                    "stripped",
                    "compiler",
                    "packer",
                ]
                .map(String::from),
            );
            result.notes.push(
                "未找到完整 ELF 文件头（文件过短或魔数不匹配），无法解析 ELF 属性；未执行该文件"
                    .into(),
            );
        }
    }
}

fn fill_archive(result: &mut ProbeResult, bytes: &[u8]) {
    let extension = result.extension.clone();
    let magic = sniff_magic(bytes);
    let format = archive_format_from_extension(extension.as_deref()).or_else(|| {
        magic
            .filter(|info| info.kind == MaterialKind::Archive)
            .map(|info| info.format)
    });

    let Some(format) = format else {
        result.archive = Some(ArchiveProbe {
            format: "unknown".to_string(),
            entry_count: 0,
            entries: Vec::new(),
            truncated: false,
            encrypted: None,
        });
        result
            .unknown_fields
            .extend(["format", "entry_count", "entries", "encrypted"].map(String::from));
        result
            .notes
            .push("无法确定归档格式（扩展名与魔数均未匹配）；未列出条目，也未解压".into());
        return;
    };

    let zip_container = matches!(format, "zip" | "apk" | "jar");
    if let Some(magic) = magic {
        if magic.kind == MaterialKind::Archive {
            let compatible = if zip_container {
                magic.format == "zip"
            } else {
                magic.format == format
            };
            if !compatible {
                result.notes.push(format!(
                    "扩展名提示归档格式为 {format}，但文件头魔数更接近 {}；请核对文件类型",
                    magic.format
                ));
            }
        }
    }

    if zip_container {
        let parsed = parse_zip(bytes, format);
        result.archive = Some(parsed.archive);
        result.unknown_fields.extend(parsed.unknown_fields);
        result.notes.extend(parsed.notes);
        if format == "apk" {
            result
                .notes
                .push("APK 使用 ZIP 容器格式：已解析中央目录，未解压 DEX/资源，也未执行".into());
        } else if format == "jar" {
            result
                .notes
                .push("JAR 使用 ZIP 容器格式：已解析中央目录，未解压类文件，也未执行".into());
        }
    } else {
        // tar / gzip / bzip2 / xz / deb / rpm: record the format only. We do
        // not decompress or list members.
        let can_encrypt = matches!(format, "7z" | "rar");
        let encrypted = if can_encrypt { None } else { Some(false) };
        result.archive = Some(ArchiveProbe {
            format: format.to_string(),
            entry_count: 0,
            entries: Vec::new(),
            truncated: false,
            encrypted,
        });
        result.unknown_fields.push("entry_count".into());
        result.unknown_fields.push("entries".into());
        if encrypted.is_none() {
            result.unknown_fields.push("encrypted".into());
        }
        result.notes.push(format!(
            "{format} 归档：仅记录格式，未解压、未列出条目（条目信息未知）"
        ));
        if extension.as_deref() == Some("tgz") {
            result
                .notes
                .push("扩展名 .tgz 通常表示 gzip 压缩的 tar；未解压验证内部结构".into());
        }
    }
}

fn fill_pdf(result: &mut ProbeResult, bytes: &[u8]) {
    let parsed = parse_pdf(bytes);
    result.pdf = Some(parsed.probe);
    result.unknown_fields.extend(parsed.unknown_fields);
    result.notes.extend(parsed.notes);
}

fn fill_image(result: &mut ProbeResult, bytes: &[u8]) {
    let extension = result.extension.clone();
    let parsed = parse_image(bytes, extension.as_deref());
    result.image = Some(parsed.probe);
    result.unknown_fields.extend(parsed.unknown_fields);
    result.notes.extend(parsed.notes);
}

fn fill_document(result: &mut ProbeResult, bytes: &[u8]) {
    let extension = result.extension.clone().unwrap_or_else(|| "unknown".into());
    result
        .unknown_fields
        .extend(["content", "page_count", "macros", "encrypted"].map(String::from));
    if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
        result.notes.push(format!(
            "{extension} 使用 OLE 复合文档容器（检测到 OLE 魔数）；未解析正文、VBA 宏与嵌入对象"
        ));
    } else if bytes.starts_with(b"PK\x03\x04") {
        result.notes.push(format!(
            "{extension} 使用 ZIP/OOXML 容器（检测到 ZIP 魔数）；未解压、未解析 XML/宏/嵌入对象"
        ));
    } else {
        result.notes.push(format!(
            "文档类型（{extension}）：未解析正文、宏与嵌入对象；仅记录大小与哈希"
        ));
    }
}

fn fill_binary(result: &mut ProbeResult, bytes: &[u8]) {
    let extension = result.extension.clone();
    let magic = sniff_magic(bytes);
    let format = magic.map(|info| info.format);
    let pe_extension = matches!(extension.as_deref(), Some("exe") | Some("dll"));

    match format {
        Some("wasm") => {
            result
                .unknown_fields
                .extend(["imports", "exports", "sections"].map(String::from));
            result.notes.push(
                "检测到 WebAssembly 魔数（\\0asm）；未解析导入/导出与代码段，也未执行".into(),
            );
        }
        Some("pe") => {
            result
                .unknown_fields
                .extend(["architecture", "imports", "packer", "sections"].map(String::from));
            result.notes.push(
                "检测到 PE 可执行文件（MZ + PE 头）；未解析节区、导入表或反汇编，也未执行".into(),
            );
        }
        Some("dex") => {
            result
                .unknown_fields
                .extend(["classes", "methods", "strings"].map(String::from));
            result
                .notes
                .push("检测到 DEX 魔数（Android 字节码）；未反编译，也未执行".into());
        }
        Some("macho") => {
            result
                .unknown_fields
                .extend(["architecture", "packer", "strings"].map(String::from));
            result
                .notes
                .push("检测到 Mach-O 魔数；未解析架构、符号与反汇编，也未执行".into());
        }
        Some(other) => {
            result
                .unknown_fields
                .extend(["architecture", "packer", "strings"].map(String::from));
            result.notes.push(format!(
                "检测到 {other} 文件头魔数，与二进制扩展名不一致；未执行或加载该文件，也未反汇编"
            ));
        }
        None => {
            if pe_extension {
                result
                    .unknown_fields
                    .extend(["architecture", "imports", "packer", "sections"].map(String::from));
                result.notes.push(
                    "扩展名提示为 PE 可执行文件，但未检测到有效 PE 头；未执行、未反汇编，也未提取字符串"
                        .into(),
                );
            } else {
                result
                    .unknown_fields
                    .extend(["architecture", "packer", "strings"].map(String::from));
                result.notes.push(
                    "二进制/可执行材料：仅记录大小与哈希；未执行、未反编译、未反汇编、未提取字符串"
                        .into(),
                );
            }
        }
    }
}

fn fill_other(result: &mut ProbeResult, bytes: &[u8]) {
    let extension = result.extension.clone();
    let magic = sniff_magic(bytes);
    let format = magic.map(|info| info.format);
    let magic_note = format
        .map(|format| format!("（文件头魔数：{format}）"))
        .unwrap_or_default();

    let is_traffic = matches!(format, Some("pcap") | Some("pcapng"))
        || matches!(
            extension.as_deref(),
            Some("pcap") | Some("pcapng") | Some("cap")
        );
    let is_sqlite = format == Some("sqlite")
        || matches!(extension.as_deref(), Some("sqlite") | Some("sqlite3"));
    let is_memory = matches!(
        extension.as_deref(),
        Some("dmp") | Some("mem") | Some("vmem") | Some("raw")
    );
    let is_disk = matches!(
        extension.as_deref(),
        Some("img")
            | Some("iso")
            | Some("rom")
            | Some("vmdk")
            | Some("vdi")
            | Some("vhd")
            | Some("vhdx")
            | Some("qcow")
            | Some("qcow2")
            | Some("vmsn")
    );
    let is_pyc = extension.as_deref() == Some("pyc");

    if is_traffic {
        result
            .unknown_fields
            .extend(["packet_count", "protocols", "encrypted"].map(String::from));
        result.notes.push(format!(
            "流量捕获文件{magic_note}：仅记录大小与哈希；未解析数据包，也未执行"
        ));
    } else if is_sqlite {
        result
            .unknown_fields
            .extend(["tables", "schema", "rows"].map(String::from));
        result.notes.push(format!(
            "SQLite 数据库文件{magic_note}：未查询表结构、行内容或 WAL；仅记录大小与哈希"
        ));
    } else if is_memory {
        result
            .unknown_fields
            .extend(["processes", "memory_regions", "os_version"].map(String::from));
        result.notes.push(format!(
            "内存/转储文件{magic_note}：未解析进程、内存区域或操作系统版本；仅记录大小与哈希"
        ));
    } else if is_disk {
        result
            .unknown_fields
            .extend(["partitions", "filesystem", "files"].map(String::from));
        result.notes.push(format!(
            "磁盘/镜像/固件文件{magic_note}：未解析分区、文件系统或文件；仅记录大小与哈希"
        ));
    } else if is_pyc {
        result
            .unknown_fields
            .extend(["python_version", "source_code"].map(String::from));
        result
            .notes
            .push("Python 字节码（pyc）文件：未反编译或执行；仅记录大小与哈希".into());
    } else {
        result.unknown_fields.push("format_details".into());
        result.notes.push(format!(
            "其他类型材料{magic_note}：未解析内部结构，也未执行；仅记录大小与哈希"
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn base_probe_result(
    material_id: &str,
    filename: &str,
    kind: MaterialKind,
    mime: &str,
    head: &[u8],
    size: u64,
    sha256: &str,
    target: Option<&str>,
    provided_info: &[String],
) -> ProbeResult {
    let (filename, filename_note) = match util::normalize_filename(filename) {
        Ok(normalized) => (normalized, None),
        Err(error) => (
            filename.trim().to_string(),
            Some(format!("文件名未通过规范化检查（{error}），按原始名称记录")),
        ),
    };
    let extension = extension_of(&filename);
    let mime = if mime.trim().is_empty() {
        default_mime(kind, extension.as_deref(), head)
    } else {
        mime.trim().to_string()
    };
    let mut result = ProbeResult {
        material_version_id: material_id.to_string(),
        filename,
        size,
        sha256: sha256.to_string(),
        kind,
        mime,
        extension,
        ..ProbeResult::default()
    };
    if let Some(note) = filename_note {
        result.notes.push(note);
    }

    if let Some(target) = target {
        result.interaction = Some(InteractionProbe {
            target: target.to_string(),
            provided_info: provided_info.to_vec(),
        });
    } else if !provided_info.is_empty() {
        result.unknown_fields.push("interaction.target".into());
        result
            .notes
            .push("提供了题目交互信息但缺少目标（target），未生成 interaction；请补充目标".into());
    }
    result
}

fn fill_kind(result: &mut ProbeResult, kind: MaterialKind, bytes: &[u8]) {
    match kind {
        MaterialKind::Text => fill_text(result, bytes),
        MaterialKind::Elf => fill_elf(result, bytes),
        MaterialKind::Archive => fill_archive(result, bytes),
        MaterialKind::Pdf => fill_pdf(result, bytes),
        MaterialKind::Image => fill_image(result, bytes),
        MaterialKind::Binary => fill_binary(result, bytes),
        MaterialKind::Document => fill_document(result, bytes),
        MaterialKind::Other => fill_other(result, bytes),
    }
}

/// Probe one material version and return structured metadata.
///
/// Pure computation: no network, no external commands, no execution and no
/// decompression. Unknown or unreliable fields are preserved in
/// `unknown_fields`; `notes` explains what was and was not determined.
pub fn probe_material(input: &ProbeInput<'_>) -> ProbeResult {
    let mut result = base_probe_result(
        input.material_id,
        input.filename,
        input.kind,
        input.mime,
        input.bytes,
        input.bytes.len() as u64,
        &util::sha256_hex(input.bytes),
        input.target,
        &input.provided_info,
    );
    fill_kind(&mut result, input.kind, input.bytes);
    dedup_preserve_order(&mut result.unknown_fields);
    dedup_preserve_order(&mut result.notes);
    result
}

fn fill_archive_large(result: &mut ProbeResult, head: &[u8], size: u64) {
    let extension = result.extension.clone();
    let magic = sniff_magic(head);
    let format = archive_format_from_extension(extension.as_deref()).or_else(|| {
        magic
            .filter(|info| info.kind == MaterialKind::Archive)
            .map(|info| info.format)
    });
    let size_label = util::human_bytes(size);
    match format {
        Some(format) => {
            let encrypted = if matches!(format, "7z" | "rar") {
                None
            } else {
                Some(false)
            };
            result.archive = Some(ArchiveProbe {
                format: format.to_string(),
                entry_count: 0,
                entries: Vec::new(),
                truncated: false,
                encrypted,
            });
            result
                .unknown_fields
                .extend(["entry_count", "entries"].map(String::from));
            if encrypted.is_none() {
                result.unknown_fields.push("encrypted".into());
            }
            result.notes.push(format!(
                "文件较大（{size_label}），仅记录基础元数据与哈希，未加载全文解析归档条目（格式：{format}）"
            ));
        }
        None => {
            result.archive = Some(ArchiveProbe {
                format: "unknown".to_string(),
                entry_count: 0,
                entries: Vec::new(),
                truncated: false,
                encrypted: None,
            });
            result
                .unknown_fields
                .extend(["format", "entry_count", "entries", "encrypted"].map(String::from));
            result.notes.push(format!(
                "文件较大（{size_label}），仅记录基础元数据与哈希，未加载全文解析归档条目；无法从扩展名或文件头确定归档格式"
            ));
        }
    }
}

/// Probe a large material using only a bounded header prefix. The full file is
/// never read into memory: text statistics, archive central directories and
/// deep structure parsing are skipped and explained in `notes`.
pub fn probe_material_large(input: &LargeProbeInput<'_>) -> ProbeResult {
    let mut result = base_probe_result(
        input.material_id,
        input.filename,
        input.kind,
        input.mime,
        input.head,
        input.size,
        input.sha256,
        input.target,
        &input.provided_info,
    );
    let size_label = util::human_bytes(input.size);
    match input.kind {
        MaterialKind::Text => {
            result.encoding = None;
            result.text = None;
            result
                .unknown_fields
                .extend(["encoding", "text"].map(String::from));
            result.notes.push(format!(
                "文件较大（{size_label}），仅记录基础元数据与哈希，未加载全文解析文本统计"
            ));
        }
        MaterialKind::Archive => fill_archive_large(&mut result, input.head, input.size),
        kind => {
            fill_kind(&mut result, kind, input.head);
            result.notes.push(format!(
                "文件较大（{size_label}），仅记录基础元数据与哈希，未加载全文解析；探测仅基于前 {} 字节前缀",
                input.head.len()
            ));
        }
    }
    dedup_preserve_order(&mut result.unknown_fields);
    dedup_preserve_order(&mut result.notes);
    result
}

#[cfg(test)]
mod tests;
