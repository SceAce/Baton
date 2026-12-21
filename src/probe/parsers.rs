//! Bounded, pure parsers used by the Probe module.
//!
//! Nothing in this file executes, loads, decompresses or extracts uploaded
//! material. Every offset is checked before slicing; malformed input yields
//! `None` / unknown markers instead of panics.

use crate::types::{ArchiveEntry, ArchiveProbe, ElfProbe, ImageProbe, MaterialKind, PdfProbe};

/// Maximum number of ZIP central-directory entries listed in a probe result.
pub(super) const MAX_ZIP_ENTRIES: usize = 50;

// ---------------------------------------------------------------------------
// Small endian-aware readers (all fixed-width reads are bounds-checked)
// ---------------------------------------------------------------------------

fn read_u16_at(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice = bytes.get(offset..end)?;
    let pair = [slice[0], slice[1]];
    Some(if big_endian {
        u16::from_be_bytes(pair)
    } else {
        u16::from_le_bytes(pair)
    })
}

fn read_u32_at(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    let quad = [slice[0], slice[1], slice[2], slice[3]];
    Some(if big_endian {
        u32::from_be_bytes(quad)
    } else {
        u32::from_le_bytes(quad)
    })
}

fn read_u64_at(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let slice = bytes.get(offset..end)?;
    let oct = [
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ];
    Some(if big_endian {
        u64::from_be_bytes(oct)
    } else {
        u64::from_le_bytes(oct)
    })
}

fn read_uint_at(bytes: &[u8], offset: usize, width: usize, big_endian: bool) -> Option<u64> {
    match width {
        4 => read_u32_at(bytes, offset, big_endian).map(u64::from),
        8 => read_u64_at(bytes, offset, big_endian),
        _ => None,
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    read_u16_at(bytes, offset, false)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    read_u32_at(bytes, offset, false)
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    read_u64_at(bytes, offset, false)
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    read_u16_at(bytes, offset, true)
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    read_u32_at(bytes, offset, true)
}

fn read_u24_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(3)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from(slice[0]) | (u32::from(slice[1]) << 8) | (u32::from(slice[2]) << 16))
}

// ---------------------------------------------------------------------------
// Magic sniffing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MagicInfo {
    pub kind: MaterialKind,
    pub mime: &'static str,
    /// Short canonical format label (`elf`, `png`, `zip`, `pcap`, ...).
    pub format: &'static str,
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&PNG_SIGNATURE)
}

fn is_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff
}

fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*")
}

fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"PK\x05\x06")
        || bytes.starts_with(b"PK\x07\x08")
}

fn is_gzip(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
}

fn is_bzip2(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes.starts_with(b"BZh") && bytes[3].is_ascii_digit() && bytes[3] != b'0'
}

fn is_xz(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00])
}

fn is_7z(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c])
}

fn is_rar(bytes: &[u8]) -> bool {
    bytes.starts_with(b"Rar!\x1a\x07\x00") || bytes.starts_with(b"Rar!\x1a\x07\x01\x00")
}

fn is_tar(bytes: &[u8]) -> bool {
    // "ustar" at offset 257 is the POSIX/GNU tar magic. Old v7 tar has no
    // magic, so those files are only recognized through the `.tar` extension.
    bytes.len() >= 262 && bytes.get(257..262) == Some(b"ustar".as_slice())
}

fn is_wasm(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00])
}

fn is_pcap(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(0..4),
        Some([0xd4, 0xc3, 0xb2, 0xa1])
            | Some([0xa1, 0xb2, 0xc3, 0xd4])
            | Some([0x4d, 0x3c, 0xb2, 0xa1])
            | Some([0xa1, 0xb2, 0x3c, 0x4d])
    )
}

fn is_pcapng(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || bytes.get(0..4) != Some(&[0x0a, 0x0d, 0x0d, 0x0a]) {
        return false;
    }
    matches!(
        bytes.get(8..12),
        Some([0x1a, 0x2b, 0x3c, 0x4d]) | Some([0x4d, 0x3c, 0x2b, 0x1a])
    )
}

fn is_sqlite(bytes: &[u8]) -> bool {
    bytes.starts_with(b"SQLite format 3\0")
}

/// "MZ" alone is far too common in arbitrary data, so require a valid PE
/// header pointer as well.
pub(super) fn looks_like_pe(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let Some(pe_offset) = read_u32_le(bytes, 0x3c) else {
        return false;
    };
    let Ok(pe_offset) = usize::try_from(pe_offset) else {
        return false;
    };
    match pe_offset.checked_add(4) {
        Some(end) if end <= bytes.len() => &bytes[pe_offset..end] == b"PE\0\0",
        _ => false,
    }
}

fn is_dex(bytes: &[u8]) -> bool {
    bytes.len() >= 8
        && bytes.get(0..4) == Some(b"dex\n".as_slice())
        && bytes[4..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == 0
}

fn is_macho(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(0..4),
        Some([0xfe, 0xed, 0xfa, 0xce])
            | Some([0xfe, 0xed, 0xfa, 0xcf])
            | Some([0xce, 0xfa, 0xed, 0xfe])
            | Some([0xcf, 0xfa, 0xed, 0xfe])
    )
}

fn looks_like_bmp(bytes: &[u8]) -> bool {
    if bytes.len() < 18 || &bytes[0..2] != b"BM" {
        return false;
    }
    // Reserved fields must be zero; the DIB header size at offset 14 must be
    // one of the known header sizes (BITMAPCOREHEADER .. BITMAPV5HEADER).
    if read_u32_le(bytes, 6).unwrap_or(1) != 0 {
        return false;
    }
    matches!(
        read_u32_le(bytes, 14),
        Some(12) | Some(40) | Some(52) | Some(56) | Some(64) | Some(108) | Some(124)
    )
}

fn looks_like_ico(bytes: &[u8]) -> bool {
    bytes.len() >= 22
        && bytes.get(0..4) == Some(&[0, 0, 1, 0])
        && read_u16_le(bytes, 4).unwrap_or(0) > 0
}

/// Identify known binary formats by magic bytes. Plain text has no magic and
/// is deliberately not reported here.
pub(super) fn sniff_magic(bytes: &[u8]) -> Option<MagicInfo> {
    macro_rules! info {
        ($kind:expr, $mime:expr, $format:expr) => {
            Some(MagicInfo {
                kind: $kind,
                mime: $mime,
                format: $format,
            })
        };
    }

    if bytes.starts_with(b"\x7fELF") {
        return info!(MaterialKind::Elf, "application/x-elf", "elf");
    }
    if is_png(bytes) {
        return info!(MaterialKind::Image, "image/png", "png");
    }
    if is_jpeg(bytes) {
        return info!(MaterialKind::Image, "image/jpeg", "jpeg");
    }
    if is_gif(bytes) {
        return info!(MaterialKind::Image, "image/gif", "gif");
    }
    if is_tiff(bytes) {
        return info!(MaterialKind::Image, "image/tiff", "tiff");
    }
    if is_webp(bytes) {
        return info!(MaterialKind::Image, "image/webp", "webp");
    }
    if looks_like_ico(bytes) {
        return info!(MaterialKind::Image, "image/x-icon", "ico");
    }
    if looks_like_bmp(bytes) {
        return info!(MaterialKind::Image, "image/bmp", "bmp");
    }
    if bytes.starts_with(b"%PDF-") {
        return info!(MaterialKind::Pdf, "application/pdf", "pdf");
    }
    if is_zip(bytes) {
        return info!(MaterialKind::Archive, "application/zip", "zip");
    }
    if is_gzip(bytes) {
        return info!(MaterialKind::Archive, "application/gzip", "gzip");
    }
    if is_bzip2(bytes) {
        return info!(MaterialKind::Archive, "application/x-bzip2", "bzip2");
    }
    if is_xz(bytes) {
        return info!(MaterialKind::Archive, "application/x-xz", "xz");
    }
    if is_7z(bytes) {
        return info!(MaterialKind::Archive, "application/x-7z-compressed", "7z");
    }
    if is_rar(bytes) {
        return info!(MaterialKind::Archive, "application/vnd.rar", "rar");
    }
    if is_tar(bytes) {
        return info!(MaterialKind::Archive, "application/x-tar", "tar");
    }
    if is_wasm(bytes) {
        return info!(MaterialKind::Binary, "application/wasm", "wasm");
    }
    if is_pcap(bytes) {
        return info!(MaterialKind::Other, "application/vnd.tcpdump.pcap", "pcap");
    }
    if is_pcapng(bytes) {
        return info!(MaterialKind::Other, "application/x-pcapng", "pcapng");
    }
    if is_sqlite(bytes) {
        return info!(MaterialKind::Other, "application/vnd.sqlite3", "sqlite");
    }
    if is_dex(bytes) {
        return info!(MaterialKind::Binary, "application/vnd.android.dex", "dex");
    }
    if is_macho(bytes) {
        return info!(MaterialKind::Binary, "application/x-mach-binary", "macho");
    }
    if looks_like_pe(bytes) {
        return info!(
            MaterialKind::Binary,
            "application/vnd.microsoft.portable-executable", "pe"
        );
    }
    None
}

// ---------------------------------------------------------------------------
// Text detection and decoding
// ---------------------------------------------------------------------------

/// Whether the bytes start with a UTF-8/UTF-16/UTF-32 byte-order mark. Such
/// files stay `Text` even when decoding fails, so probing can report the
/// encoding as unknown instead of reclassifying them as arbitrary binaries.
pub(super) fn has_text_bom(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xef, 0xbb, 0xbf])
        || bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || bytes.starts_with(&[0x00, 0x00, 0xfe, 0xff])
}

/// Whether content under a text-like extension should still be treated as
/// text. Binary payloads disguised with a `.txt` extension are handed back to
/// magic sniffing / the `Binary` kind, while printable single-byte encodings
/// (e.g. GBK) stay `Text` and are reported as having an unknown encoding.
pub(super) fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return std::str::from_utf8(&bytes[3..]).is_ok();
    }
    if bytes.starts_with(&[0xff, 0xfe, 0x00, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0xfe, 0xff])
    {
        // UTF-32 with BOM is a text encoding we do not decode; keep it Text so
        // the probe reports the encoding as unknown instead of guessing.
        return true;
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        return decode_utf16_with_bom(bytes).is_some();
    }
    if std::str::from_utf8(bytes).is_ok() {
        return !bytes.contains(&0);
    }
    if bytes.contains(&0) {
        return false;
    }
    let printable = bytes
        .iter()
        .filter(|&&b| b >= 0x20 && b != 0x7f || matches!(b, b'\n' | b'\r' | b'\t'))
        .count();
    (printable as f64) / (bytes.len() as f64) >= 0.85
}

/// Like [`looks_like_text`], but tolerates a byte prefix that was truncated in
/// the middle of a UTF-8/UTF-16 character. Used for bounded large-file headers.
pub(super) fn looks_like_text_prefix(bytes: &[u8], truncated: bool) -> bool {
    if !truncated || bytes.is_empty() {
        return looks_like_text(bytes);
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return utf8_prefix_valid(&bytes[3..]);
    }
    if bytes.starts_with(&[0xff, 0xfe, 0x00, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0xfe, 0xff])
    {
        return true;
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let mut len = bytes.len();
        if !(len - 2).is_multiple_of(2) {
            len -= 1;
        }
        // A truncated prefix may cut a surrogate pair; allow dropping one or
        // two trailing UTF-16 code units.
        for _ in 0..3 {
            if len >= 2 && decode_utf16_with_bom(&bytes[..len]).is_some() {
                return true;
            }
            if len <= 4 {
                break;
            }
            len -= 2;
        }
        return false;
    }
    if utf8_prefix_is_text(bytes) {
        return true;
    }
    if bytes.contains(&0) {
        return false;
    }
    let printable = bytes
        .iter()
        .filter(|&&b| b >= 0x20 && b != 0x7f || matches!(b, b'\n' | b'\r' | b'\t'))
        .count();
    (printable as f64) / (bytes.len() as f64) >= 0.85
}

fn utf8_prefix_is_text(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(text) => !text.as_bytes().contains(&0),
        Err(err) if err.error_len().is_none() => !bytes[..err.valid_up_to()].contains(&0),
        Err(_) => false,
    }
}

fn utf8_prefix_valid(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) => err.error_len().is_none(),
    }
}

/// Decode UTF-16 with a BOM (`FF FE` little-endian, `FE FF` big-endian).
/// Returns `None` for odd lengths, unpaired surrogates or UTF-32 BOMs.
fn decode_utf16_with_bom(bytes: &[u8]) -> Option<(String, &'static str)> {
    let (little_endian, body) = if bytes.starts_with(&[0xff, 0xfe]) {
        if bytes.starts_with(&[0xff, 0xfe, 0x00, 0x00]) {
            return None; // UTF-32LE BOM
        }
        (true, &bytes[2..])
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        (false, &bytes[2..])
    } else {
        return None;
    };
    if body.len() % 2 != 0 {
        return None;
    }
    let units = body.as_chunks::<2>().0.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        }
    });
    let text = char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()?;
    Some((
        text,
        if little_endian {
            "utf-16le"
        } else {
            "utf-16be"
        },
    ))
}

pub(super) struct DecodedText {
    pub text: String,
    pub encoding: &'static str,
}

/// Decode a text material. UTF-8 (with or without BOM) and BOM-marked UTF-16
/// are decoded; anything else is reported as `Err` so the caller can mark the
/// encoding as unknown instead of guessing.
pub(super) fn decode_text(bytes: &[u8]) -> Result<DecodedText, &'static str> {
    if bytes.is_empty() {
        return Ok(DecodedText {
            text: String::new(),
            encoding: "ascii",
        });
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return match std::str::from_utf8(&bytes[3..]) {
            Ok(text) => Ok(DecodedText {
                text: text.to_string(),
                encoding: "utf-8-bom",
            }),
            Err(_) => Err("包含 UTF-8 BOM 但其余内容不是合法 UTF-8"),
        };
    }
    if bytes.starts_with(&[0xff, 0xfe, 0x00, 0x00]) || bytes.starts_with(&[0x00, 0x00, 0xfe, 0xff])
    {
        return Err("检测到 UTF-32 BOM，当前仅支持 UTF-8 与 UTF-16 解码");
    }
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        return match decode_utf16_with_bom(bytes) {
            Some((text, encoding)) => Ok(DecodedText { text, encoding }),
            None => Err("UTF-16 BOM 内容无法解码（长度为奇数或包含非法代理对）"),
        };
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => {
            if text.contains('\0') {
                Err("包含 NUL 字节，不是可可靠解码的文本")
            } else {
                let encoding = if bytes.is_ascii() { "ascii" } else { "utf-8" };
                Ok(DecodedText {
                    text: text.to_string(),
                    encoding,
                })
            }
        }
        Err(_) => Err("不是合法 UTF-8，且未检测到 UTF-8/UTF-16 BOM"),
    }
}

// ---------------------------------------------------------------------------
// ELF
// ---------------------------------------------------------------------------

pub(super) struct ElfParse {
    pub probe: ElfProbe,
    pub unknown_fields: Vec<String>,
    pub notes: Vec<String>,
}

fn elf_type_name(value: u16) -> Option<&'static str> {
    match value {
        0 => Some("ET_NONE"),
        1 => Some("ET_REL"),
        2 => Some("ET_EXEC"),
        3 => Some("ET_DYN"),
        4 => Some("ET_CORE"),
        _ => None,
    }
}

fn machine_name(value: u16) -> Option<&'static str> {
    match value {
        2 => Some("SPARC"),
        3 => Some("x86"),
        4 => Some("68K"),
        5 => Some("88K"),
        8 => Some("MIPS"),
        20 => Some("PowerPC"),
        21 => Some("PowerPC64"),
        22 => Some("s390"),
        40 => Some("ARM"),
        42 => Some("SuperH"),
        43 => Some("SPARC V9"),
        50 => Some("IA-64"),
        62 => Some("x86-64"),
        183 => Some("AArch64"),
        243 => Some("RISC-V"),
        247 => Some("BPF"),
        258 => Some("LoongArch"),
        _ => None,
    }
}

/// Parse the fixed ELF header (`e_ident` + `e_type`/`e_machine`/`e_entry`).
///
/// Only fields that can be read reliably are filled. `stripped`, `compiler`
/// and `packer` are never guessed; they are always reported as unknown. An
/// invalid magic / too-short header returns `None`.
pub(super) fn parse_elf(bytes: &[u8]) -> Option<ElfParse> {
    const ELF_MAGIC: &[u8] = b"\x7fELF";
    if bytes.len() < 16 || !bytes.starts_with(ELF_MAGIC) {
        return None;
    }

    let mut unknown_fields: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    let class = match bytes[4] {
        1 => Some("ELF32"),
        2 => Some("ELF64"),
        _ => {
            unknown_fields.push("class".into());
            notes.push(format!(
                "EI_CLASS=0x{:02x} 不是已知的 32/64 位标记，位宽未知",
                bytes[4]
            ));
            None
        }
    };
    let big_endian = match bytes[5] {
        1 => Some(false),
        2 => Some(true),
        _ => {
            unknown_fields.push("endianness".into());
            notes.push(format!(
                "EI_DATA=0x{:02x} 无效，无法可靠解析多字节字段（字节序未知）",
                bytes[5]
            ));
            None
        }
    };
    let endianness = match big_endian {
        Some(false) => "little",
        Some(true) => "big",
        None => "unknown",
    };

    let mut elf_type = "unknown".to_string();
    let mut machine = "unknown".to_string();
    let mut entry: u64 = 0;

    if let Some(big) = big_endian {
        if bytes.len() >= 20 {
            let e_type = read_u16_at(bytes, 16, big).unwrap_or(0);
            let e_machine = read_u16_at(bytes, 18, big).unwrap_or(0);
            match elf_type_name(e_type) {
                Some(name) => elf_type = name.to_string(),
                None => {
                    elf_type = format!("unknown(0x{e_type:04x})");
                    unknown_fields.push("elf_type".into());
                    notes.push(format!(
                        "e_type=0x{e_type:04x} 未在常见类型表中，保留原始编号"
                    ));
                }
            }
            match machine_name(e_machine) {
                Some(name) => machine = name.to_string(),
                None => {
                    machine = format!("unknown(0x{e_machine:04x})");
                    unknown_fields.push("machine".into());
                    notes.push(format!(
                        "e_machine=0x{e_machine:04x} 未在常见映射表中，保留原始编号"
                    ));
                }
            }
        } else {
            unknown_fields.push("elf_type".into());
            unknown_fields.push("machine".into());
            notes.push("ELF 头不完整：缺少 e_type / e_machine 字段".into());
        }

        let entry_width = match class {
            Some("ELF32") => 4usize,
            Some("ELF64") => 8usize,
            _ => 0usize,
        };
        if entry_width == 0 {
            unknown_fields.push("entry".into());
        } else {
            match read_uint_at(bytes, 24, entry_width, big) {
                Some(value) => entry = value,
                None => {
                    unknown_fields.push("entry".into());
                    notes.push("ELF 头不完整：缺少 e_entry 字段".into());
                }
            }
        }
    } else {
        unknown_fields.push("elf_type".into());
        unknown_fields.push("machine".into());
        unknown_fields.push("entry".into());
    }

    // These can never be determined reliably from the ELF header alone. Do not
    // guess from symbol tables, section names or embedded strings.
    unknown_fields.extend(["stripped", "compiler", "packer"].map(String::from));
    notes.push(
        "已解析 ELF 固定头；stripped、compiler、packer 无法仅凭文件头可靠判断，保留为未知（未执行/未加载该文件）"
            .into(),
    );

    let class_label = class.unwrap_or("unknown");
    Some(ElfParse {
        probe: ElfProbe {
            class: class_label.to_string(),
            endianness: endianness.to_string(),
            elf_type,
            machine,
            entry,
            stripped: None,
        },
        unknown_fields,
        notes,
    })
}

// ---------------------------------------------------------------------------
// ZIP / archives
// ---------------------------------------------------------------------------

pub(super) struct ZipParse {
    pub archive: ArchiveProbe,
    pub unknown_fields: Vec<String>,
    pub notes: Vec<String>,
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(22 + usize::from(u16::MAX));
    // First pass: the EOCD record ends exactly at the end of the file, which is
    // the normal layout and avoids false hits on "PK\x05\x06" inside a comment
    // or appended data.
    let mut pos = bytes.len() - 22;
    loop {
        if bytes.get(pos..pos + 4) == Some(b"PK\x05\x06") {
            if let Some(comment_len) = read_u16_le(bytes, pos + 20) {
                if pos + 22 + usize::from(comment_len) == bytes.len() {
                    return Some(pos);
                }
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    // Second pass: tolerate trailing data after the EOCD record.
    let mut pos = bytes.len() - 22;
    loop {
        if bytes.get(pos..pos + 4) == Some(b"PK\x05\x06") {
            if let Some(comment_len) = read_u16_le(bytes, pos + 20) {
                if pos + 22 + usize::from(comment_len) <= bytes.len() {
                    return Some(pos);
                }
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    None
}

struct Zip64Info {
    entries_total: Option<u64>,
    cd_size: Option<u64>,
    cd_offset: Option<u64>,
}

fn parse_zip64(bytes: &[u8], eocd_pos: usize) -> Option<Zip64Info> {
    let locator_pos = eocd_pos.checked_sub(20)?;
    if locator_pos.checked_add(20)? > bytes.len() {
        return None;
    }
    if bytes.get(locator_pos..locator_pos + 4) != Some(b"PK\x06\x07") {
        return None;
    }
    let z64_offset = usize::try_from(read_u64_le(bytes, locator_pos + 8)?).ok()?;
    if z64_offset.checked_add(56)? > bytes.len() {
        return None;
    }
    if bytes.get(z64_offset..z64_offset + 4) != Some(b"PK\x06\x06") {
        return None;
    }
    // ZIP64 EOCD: total entries @32, central directory size @40, offset @48.
    Some(Zip64Info {
        entries_total: read_u64_le(bytes, z64_offset + 32),
        cd_size: read_u64_le(bytes, z64_offset + 40),
        cd_offset: read_u64_le(bytes, z64_offset + 48),
    })
}

/// Resolve ZIP64 extended sizes from the central-directory extra field.
/// Returns `(compressed, uncompressed, local_header_offset)`.
fn resolve_zip64_sizes(
    extra: &[u8],
    compressed32: u32,
    uncompressed32: u32,
    local_header32: u32,
) -> (Option<u64>, Option<u64>, Option<u64>) {
    let mut compressed = if compressed32 == 0xffff_ffff {
        None
    } else {
        Some(u64::from(compressed32))
    };
    let mut uncompressed = if uncompressed32 == 0xffff_ffff {
        None
    } else {
        Some(u64::from(uncompressed32))
    };
    let mut local_header = if local_header32 == 0xffff_ffff {
        None
    } else {
        Some(u64::from(local_header32))
    };
    if compressed32 != 0xffff_ffff && uncompressed32 != 0xffff_ffff && local_header32 != 0xffff_ffff
    {
        return (compressed, uncompressed, local_header);
    }
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
        let field_size = usize::from(u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]));
        let data_start = pos + 4;
        let Some(data_end) = data_start.checked_add(field_size) else {
            break;
        };
        if data_end > extra.len() {
            break;
        }
        if header_id == 0x0001 {
            let data = &extra[data_start..data_end];
            let mut cursor = 0usize;
            if uncompressed32 == 0xffff_ffff {
                match read_u64_le(data, cursor) {
                    Some(value) => {
                        uncompressed = Some(value);
                        cursor += 8;
                    }
                    None => return (compressed, uncompressed, local_header),
                }
            }
            if compressed32 == 0xffff_ffff {
                match read_u64_le(data, cursor) {
                    Some(value) => {
                        compressed = Some(value);
                        cursor += 8;
                    }
                    None => return (compressed, uncompressed, local_header),
                }
            }
            if local_header32 == 0xffff_ffff {
                if let Some(value) = read_u64_le(data, cursor) {
                    local_header = Some(value);
                }
            }
            break;
        }
        pos = data_end;
    }
    (compressed, uncompressed, local_header)
}

fn archive_placeholder(
    format: &str,
    entry_count: u64,
    encrypted: Option<bool>,
    unknown_fields: Vec<String>,
    notes: Vec<String>,
) -> ZipParse {
    ZipParse {
        archive: ArchiveProbe {
            format: format.to_string(),
            entry_count,
            entries: Vec::new(),
            truncated: false,
            encrypted,
        },
        unknown_fields,
        notes,
    }
}

/// Parse a ZIP central directory (also used for APK/JAR, which are ZIP
/// containers). Entries are listed up to [`MAX_ZIP_ENTRIES`]; nothing is
/// decompressed. Corrupt, truncated or ZIP64 input degrades to unknown fields.
pub(super) fn parse_zip(bytes: &[u8], format_label: &str) -> ZipParse {
    let mut unknown_fields: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let zip_header_present = is_zip(bytes);

    let Some(eocd_pos) = find_eocd(bytes) else {
        if !zip_header_present {
            notes.push(format!(
                "文件头不是 ZIP 魔数，且未找到有效的 ZIP 结束记录（EOCD）；按 {format_label} 归档记录，但无法列出条目（文件可能损坏或扩展名与实际格式不符），也未解压"
            ));
        } else {
            notes.push(
                "未找到有效的 ZIP 结束记录（EOCD），中央目录缺失或文件损坏；无法列出条目，也未解压"
                    .into(),
            );
        }
        unknown_fields.extend(["entry_count", "entries", "encrypted"].map(String::from));
        return archive_placeholder(format_label, 0, None, unknown_fields, notes);
    };

    let mut entries_total = u64::from(read_u16_le(bytes, eocd_pos + 10).unwrap_or(0));
    let mut entries_on_disk = u64::from(read_u16_le(bytes, eocd_pos + 8).unwrap_or(0));
    let mut cd_size = u64::from(read_u32_le(bytes, eocd_pos + 12).unwrap_or(0));
    let mut cd_offset = u64::from(read_u32_le(bytes, eocd_pos + 16).unwrap_or(0));
    let disk_number = read_u16_le(bytes, eocd_pos + 4).unwrap_or(0);
    let cd_disk = read_u16_le(bytes, eocd_pos + 6).unwrap_or(0);

    let needs_zip64 = entries_total == 0xffff
        || entries_on_disk == 0xffff
        || cd_size == 0xffff_ffff
        || cd_offset == 0xffff_ffff
        || disk_number == 0xffff
        || cd_disk == 0xffff;
    let mut entry_count_known = true;
    let mut cd_known = true;
    if needs_zip64 {
        match parse_zip64(bytes, eocd_pos) {
            Some(info) => {
                if let Some(value) = info.entries_total {
                    entries_total = value;
                    entries_on_disk = value;
                } else if entries_total == 0xffff {
                    entry_count_known = false;
                }
                if let Some(value) = info.cd_size {
                    cd_size = value;
                } else if cd_size == 0xffff_ffff {
                    cd_known = false;
                }
                if let Some(value) = info.cd_offset {
                    cd_offset = value;
                } else if cd_offset == 0xffff_ffff {
                    cd_known = false;
                }
                notes.push("检测到 ZIP64 结束记录，使用 64 位条目数/偏移（不跟随分卷）".into());
            }
            None => {
                notes.push(
                    "EOCD 含 ZIP64 标记，但 ZIP64 定位器/结束记录缺失或损坏；无法可靠确定条目数与中央目录"
                        .into(),
                );
                if entries_total == 0xffff || entries_on_disk == 0xffff {
                    entry_count_known = false;
                }
                if cd_size == 0xffff_ffff || cd_offset == 0xffff_ffff {
                    cd_known = false;
                }
            }
        }
    }

    if disk_number != 0 || cd_disk != 0 {
        notes.push("ZIP 为分卷/多磁盘归档，当前仅支持单卷解析；条目信息可能不完整".into());
    }
    if entry_count_known && disk_number == 0 && entries_on_disk != entries_total {
        notes.push(
            "ZIP EOCD 中“本卷条目数”与“总条目数”不一致，文件可能损坏或为分卷归档；按总条目数解析"
                .into(),
        );
    }

    if !entry_count_known || !cd_known {
        unknown_fields.extend(["entry_count", "entries", "encrypted"].map(String::from));
        return archive_placeholder(format_label, 0, None, unknown_fields, notes);
    }

    // Guard against absurd declared counts in malformed/ZIP64 records before
    // doing any per-entry work.
    if entries_total > 1_000_000 {
        notes.push(format!(
            "ZIP EOCD 声明条目数异常（{entries_total}），拒绝遍历中央目录"
        ));
        unknown_fields.extend(["entry_count", "entries", "encrypted"].map(String::from));
        return archive_placeholder(format_label, 0, None, unknown_fields, notes);
    }

    if entries_total == 0 {
        if cd_size == 0 {
            return archive_placeholder(format_label, 0, Some(false), unknown_fields, notes);
        }
        notes.push("ZIP EOCD 声明 0 个条目但中央目录非空，文件头信息不一致，按损坏处理".into());
        unknown_fields.extend(["entries", "encrypted"].map(String::from));
        return archive_placeholder(format_label, 0, None, unknown_fields, notes);
    }

    let cd_size_usize = match usize::try_from(cd_size) {
        Ok(value) => value,
        Err(_) => {
            notes.push("ZIP 中央目录大小超出当前平台寻址范围".into());
            unknown_fields.extend(["entries", "encrypted"].map(String::from));
            return archive_placeholder(format_label, entries_total, None, unknown_fields, notes);
        }
    };
    let cd_offset_usize = usize::try_from(cd_offset).ok();

    let mut cd_start: Option<usize> = None;
    if let Some(offset) = cd_offset_usize {
        if let Some(end) = offset.checked_add(cd_size_usize) {
            let signature_end = offset.checked_add(4);
            if end <= bytes.len()
                && signature_end
                    .is_some_and(|sig_end| bytes.get(offset..sig_end) == Some(b"PK\x01\x02"))
            {
                cd_start = Some(offset);
            }
        }
    }
    if cd_start.is_none() {
        // Tolerate prepended data (SFX/self-extracting archives): the central
        // directory normally ends exactly at the EOCD record.
        if let Some(alt) = eocd_pos.checked_sub(cd_size_usize) {
            if alt
                .checked_add(cd_size_usize)
                .is_some_and(|end| end <= bytes.len())
                && bytes.get(alt..alt + 4) == Some(b"PK\x01\x02")
            {
                cd_start = Some(alt);
                notes.push(
                    "ZIP 中央目录偏移与 EOCD 不一致，已按 EOCD 位置校正（可能包含前置/自解压数据）"
                        .into(),
                );
            }
        }
    }
    let Some(cd_start) = cd_start else {
        notes.push(
            "无法定位 ZIP 中央目录（偏移/大小越界或签名不符），文件可能损坏；未列出条目，也未解压"
                .into(),
        );
        unknown_fields.extend(["entries", "encrypted"].map(String::from));
        return archive_placeholder(format_label, entries_total, None, unknown_fields, notes);
    };
    if !zip_header_present {
        notes.push(
            "文件头不是 ZIP 本地文件头魔数（可能为自解压或追加数据），已依据 EOCD 解析中央目录"
                .into(),
        );
    }

    let cd_end = cd_start + cd_size_usize;
    let limit = (entries_total as usize).min(MAX_ZIP_ENTRIES);
    let mut entries: Vec<ArchiveEntry> = Vec::with_capacity(limit);
    let mut encrypted_any = false;
    let mut entry_sizes_unknown = false;
    let mut corrupt = false;
    let mut cursor = cd_start;
    let mut parsed = 0usize;

    while parsed < limit {
        let header_end = cursor.checked_add(46);
        let Some(header_end) = header_end else {
            corrupt = true;
            break;
        };
        if header_end > cd_end || header_end > bytes.len() {
            corrupt = true;
            break;
        }
        if bytes.get(cursor..cursor + 4) != Some(b"PK\x01\x02") {
            corrupt = true;
            break;
        }
        let flags = read_u16_le(bytes, cursor + 8).unwrap_or(0);
        let compressed32 = read_u32_le(bytes, cursor + 20).unwrap_or(0);
        let uncompressed32 = read_u32_le(bytes, cursor + 24).unwrap_or(0);
        let name_len = usize::from(read_u16_le(bytes, cursor + 28).unwrap_or(0));
        let extra_len = usize::from(read_u16_le(bytes, cursor + 30).unwrap_or(0));
        let comment_len = usize::from(read_u16_le(bytes, cursor + 32).unwrap_or(0));
        let local32 = read_u32_le(bytes, cursor + 42).unwrap_or(0);

        let name_start = cursor + 46;
        let Some(extra_start) = name_start.checked_add(name_len) else {
            corrupt = true;
            break;
        };
        let Some(next) = extra_start
            .checked_add(extra_len)
            .and_then(|value| value.checked_add(comment_len))
        else {
            corrupt = true;
            break;
        };
        if next > cd_end || next > bytes.len() {
            corrupt = true;
            break;
        }

        let name = String::from_utf8_lossy(&bytes[name_start..extra_start]).into_owned();
        let extra = &bytes[extra_start..extra_start + extra_len];
        let (compressed, uncompressed, _local) =
            resolve_zip64_sizes(extra, compressed32, uncompressed32, local32);
        let encrypted = (flags & 0x0001) != 0 || (flags & 0x0040) != 0;
        if encrypted {
            encrypted_any = true;
        }
        if compressed.is_none() || uncompressed.is_none() {
            entry_sizes_unknown = true;
            notes.push(format!(
                "ZIP 条目“{}”的 ZIP64 扩展大小缺失或损坏，压缩/未压缩大小保留为未知",
                truncate_label(&name)
            ));
        }
        entries.push(ArchiveEntry {
            name,
            compressed_size: compressed,
            uncompressed_size: uncompressed,
            encrypted: Some(encrypted),
        });
        parsed += 1;
        cursor = next;
    }

    let truncated = entries_total > MAX_ZIP_ENTRIES as u64;
    let complete = !corrupt && !truncated && parsed as u64 == entries_total;
    let encrypted = if complete {
        Some(encrypted_any)
    } else if encrypted_any {
        Some(true)
    } else {
        None
    };

    if corrupt {
        notes.push(format!(
            "ZIP 中央目录在第 {} 个条目处损坏或提前结束，仅列出已成功解析的 {} 个条目；未解压",
            parsed + 1,
            parsed
        ));
    }
    if truncated {
        notes.push(format!(
            "ZIP 条目数 {entries_total} 超过上限 {MAX_ZIP_ENTRIES}，仅列出前 {} 个；未解压",
            entries.len()
        ));
    }
    if corrupt || truncated {
        unknown_fields.push("entries".into());
    }
    if entry_sizes_unknown {
        unknown_fields.push("entry_sizes".into());
    }
    if encrypted.is_none() {
        unknown_fields.push("encrypted".into());
    }

    ZipParse {
        archive: ArchiveProbe {
            format: format_label.to_string(),
            entry_count: entries_total,
            entries,
            truncated,
            encrypted,
        },
        unknown_fields,
        notes,
    }
}

fn truncate_label(name: &str) -> String {
    let mut out: String = name.chars().take(80).collect();
    if name.chars().count() > 80 {
        out.push('…');
    }
    out
}

/// Map an archive extension to a canonical format label (`zip`, `gzip`, ...).
pub(super) fn archive_format_from_extension(extension: Option<&str>) -> Option<&'static str> {
    match extension {
        Some("zip") => Some("zip"),
        Some("apk") => Some("apk"),
        Some("jar") => Some("jar"),
        Some("tar") => Some("tar"),
        Some("ova") => Some("tar"),
        Some("gz") | Some("tgz") => Some("gzip"),
        Some("bz2") => Some("bzip2"),
        Some("xz") => Some("xz"),
        Some("7z") => Some("7z"),
        Some("rar") => Some("rar"),
        Some("deb") => Some("deb"),
        Some("rpm") => Some("rpm"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

pub(super) struct PdfParse {
    pub probe: PdfProbe,
    pub unknown_fields: Vec<String>,
    pub notes: Vec<String>,
}

pub(super) fn parse_pdf(bytes: &[u8]) -> PdfParse {
    let mut unknown_fields: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    let header = if bytes.starts_with(b"%PDF-") {
        let mut version = String::new();
        for &byte in bytes[5..].iter().take(8) {
            if byte.is_ascii_digit() || byte == b'.' {
                version.push(char::from(byte));
            } else {
                break;
            }
        }
        let valid = version.contains('.')
            && version.chars().any(|c| c.is_ascii_digit())
            && !version.starts_with('.')
            && !version.ends_with('.');
        if valid {
            Some(format!("PDF-{version}"))
        } else {
            None
        }
    } else {
        None
    };
    let header_known = header.is_some();
    if !header_known {
        unknown_fields.push("header".into());
        notes.push(
            "未找到有效的 %PDF- 文件头与版本号，PDF 版本未知（文件可能损坏或扩展名与实际格式不符）"
                .into(),
        );
    }

    let encrypted = if header_known {
        let has_encrypt_token = bytes.windows(8).any(|window| window == b"/Encrypt");
        if has_encrypt_token {
            notes.push("检测到 /Encrypt 关键字，按启发式判断为加密 PDF".into());
            Some(true)
        } else {
            notes.push("未检测到 /Encrypt 关键字，按启发式判断为未加密 PDF".into());
            Some(false)
        }
    } else {
        unknown_fields.push("encrypted".into());
        None
    };

    unknown_fields.push("page_count".into());
    notes.push(
        "未解析 PDF 页数（页面对象可能位于压缩对象流中），保留为未知；未执行 PDF 内嵌脚本或 JavaScript"
            .into(),
    );

    PdfParse {
        probe: PdfProbe {
            header: header.unwrap_or_else(|| "unknown".to_string()),
            encrypted,
            page_count: None,
        },
        unknown_fields,
        notes,
    }
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

pub(super) struct ImageParse {
    pub probe: ImageProbe,
    pub unknown_fields: Vec<String>,
    pub notes: Vec<String>,
}

fn parse_png_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 24 || !is_png(bytes) {
        return None;
    }
    let chunk_len = read_u32_be(bytes, 8)?;
    if chunk_len != 13 || bytes.get(12..16) != Some(b"IHDR".as_slice()) {
        return None;
    }
    let width = u64::from(read_u32_be(bytes, 16)?);
    let height = u64::from(read_u32_be(bytes, 20)?);
    (width > 0 && height > 0).then_some((width, height))
}

fn is_jpeg_sof(marker: u8) -> bool {
    matches!(
        marker,
        0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
    )
}

fn parse_jpeg_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if !is_jpeg(bytes) {
        return None;
    }
    let mut pos = 2usize;
    let mut guard = 0usize;
    while pos < bytes.len() && guard < 4096 {
        guard += 1;
        if bytes[pos] != 0xff {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xff {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        let marker = bytes[pos];
        pos += 1;
        match marker {
            0xd8 | 0x01 | 0xd0..=0xd7 => continue,
            0xd9 | 0xda => return None,
            _ => {}
        }
        if pos.checked_add(2)? > bytes.len() {
            return None;
        }
        let segment_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if segment_len < 2 {
            return None;
        }
        let segment_end = pos.checked_add(segment_len)?;
        if segment_end > bytes.len() {
            return None;
        }
        if is_jpeg_sof(marker) {
            if segment_len < 7 {
                return None;
            }
            let height = u64::from(read_u16_be(bytes, pos + 3)?);
            let width = u64::from(read_u16_be(bytes, pos + 5)?);
            return (width > 0 && height > 0).then_some((width, height));
        }
        pos = segment_end;
    }
    None
}

fn parse_gif_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 10 || !is_gif(bytes) {
        return None;
    }
    let width = u64::from(read_u16_le(bytes, 6)?);
    let height = u64::from(read_u16_le(bytes, 8)?);
    (width > 0 && height > 0).then_some((width, height))
}

fn parse_bmp_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 26 || !looks_like_bmp(bytes) {
        return None;
    }
    let dib_size = read_u32_le(bytes, 14)?;
    if dib_size == 12 {
        let width = u64::from(read_u16_le(bytes, 18)?);
        let height = u64::from(read_u16_le(bytes, 20)?);
        (width > 0 && height > 0).then_some((width, height))
    } else {
        let width = read_u32_le(bytes, 18)? as i32;
        let height = read_u32_le(bytes, 22)? as i32;
        if width > 0 && height != 0 {
            Some((width as u64, height.unsigned_abs() as u64))
        } else {
            None
        }
    }
}

fn parse_webp_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 20 || !is_webp(bytes) {
        return None;
    }
    let mut pos = 12usize;
    let mut guard = 0usize;
    while pos.checked_add(8)? <= bytes.len() && guard < 64 {
        guard += 1;
        let fourcc = bytes.get(pos..pos + 4)?;
        let size = read_u32_le(bytes, pos + 4)? as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(size)?;
        if payload_end > bytes.len() {
            return None;
        }
        let payload = &bytes[payload_start..payload_end];
        match fourcc {
            b"VP8 " if payload.len() >= 10 && payload.get(3..6) == Some(&[0x9d, 0x01, 0x2a]) => {
                let width = u64::from(read_u16_le(payload, 6)? & 0x3fff);
                let height = u64::from(read_u16_le(payload, 8)? & 0x3fff);
                return (width > 0 && height > 0).then_some((width, height));
            }
            b"VP8L" if payload.len() >= 5 && payload[0] == 0x2f => {
                let bits = read_u32_le(payload, 1)?;
                let width = u64::from((bits & 0x3fff) + 1);
                let height = u64::from(((bits >> 14) & 0x3fff) + 1);
                return Some((width, height));
            }
            b"VP8X" if payload.len() >= 10 => {
                let width = u64::from(read_u24_le(payload, 4)? + 1);
                let height = u64::from(read_u24_le(payload, 7)? + 1);
                return Some((width, height));
            }
            _ => {}
        }
        // RIFF chunks are padded to an even size.
        pos = payload_end.checked_add(size & 1)?;
    }
    None
}

fn parse_tiff_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    let big_endian = if bytes.starts_with(b"II*\0") {
        false
    } else if bytes.starts_with(b"MM\0*") {
        true
    } else {
        return None;
    };
    let ifd_offset = usize::try_from(read_u32_at(bytes, 4, big_endian)?).ok()?;
    let entry_count = read_u16_at(bytes, ifd_offset, big_endian)?;
    let mut width: Option<u64> = None;
    let mut height: Option<u64> = None;
    for index in 0..usize::from(entry_count).min(512) {
        let entry_offset = ifd_offset
            .checked_add(2)?
            .checked_add(index.checked_mul(12)?)?;
        if entry_offset.checked_add(12)? > bytes.len() {
            break;
        }
        let tag = read_u16_at(bytes, entry_offset, big_endian)?;
        let field_type = read_u16_at(bytes, entry_offset + 2, big_endian)?;
        let count = read_u32_at(bytes, entry_offset + 4, big_endian)?;
        if count != 1 {
            continue;
        }
        let value = match field_type {
            3 => u64::from(read_u16_at(bytes, entry_offset + 8, big_endian)?),
            4 => u64::from(read_u32_at(bytes, entry_offset + 8, big_endian)?),
            _ => continue,
        };
        if tag == 256 {
            width = Some(value);
        } else if tag == 257 {
            height = Some(value);
        }
    }
    match (width, height) {
        (Some(width), Some(height)) if width > 0 && height > 0 => Some((width, height)),
        _ => None,
    }
}

fn parse_ico_dims(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 22 || bytes.get(0..4) != Some(&[0, 0, 1, 0]) {
        return None;
    }
    if read_u16_le(bytes, 4)? == 0 {
        return None;
    }
    // First ICONDIRENTRY starts at offset 6: width byte, height byte (0 = 256).
    let width = match bytes[6] {
        0 => 256,
        value => u64::from(value),
    };
    let height = match bytes[7] {
        0 => 256,
        value => u64::from(value),
    };
    Some((width, height))
}

fn image_format_for_extension(extension: Option<&str>) -> Option<&'static str> {
    match extension {
        Some("png") => Some("png"),
        Some("jpg") | Some("jpeg") => Some("jpeg"),
        Some("gif") => Some("gif"),
        Some("bmp") => Some("bmp"),
        Some("webp") => Some("webp"),
        Some("ico") => Some("ico"),
        Some("tif") | Some("tiff") => Some("tiff"),
        Some("svg") => Some("svg"),
        _ => None,
    }
}

/// Parse image dimensions from known headers. When the bytes do not match any
/// known image signature, the format is reported as `unknown` (the extension
/// alone is not trusted) and width/height are unknown.
pub(super) fn parse_image(bytes: &[u8], extension: Option<&str>) -> ImageParse {
    let mut unknown_fields: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    let mut format: Option<&'static str> = None;
    let mut dims: Option<(u64, u64)> = None;

    if is_png(bytes) {
        format = Some("png");
        dims = parse_png_dims(bytes);
    } else if is_jpeg(bytes) {
        format = Some("jpeg");
        dims = parse_jpeg_dims(bytes);
    } else if is_gif(bytes) {
        format = Some("gif");
        dims = parse_gif_dims(bytes);
    } else if looks_like_bmp(bytes) {
        format = Some("bmp");
        dims = parse_bmp_dims(bytes);
    } else if is_webp(bytes) {
        format = Some("webp");
        dims = parse_webp_dims(bytes);
    } else if is_tiff(bytes) {
        format = Some("tiff");
        dims = parse_tiff_dims(bytes);
    } else if looks_like_ico(bytes) {
        format = Some("ico");
        dims = parse_ico_dims(bytes);
    } else if image_format_for_extension(extension) == Some("svg") {
        // SVG is XML text; width/height may be percentages or viewBox-only, so
        // we do not guess raster dimensions.
        format = Some("svg");
    }

    let Some(detected_format) = format else {
        unknown_fields.extend(["format", "width", "height"].map(String::from));
        notes.push(format!(
            "未识别图片文件头（扩展名提示为 {}）；文件可能损坏、截断或与扩展名不符，宽高未知",
            extension.unwrap_or("无扩展名")
        ));
        return ImageParse {
            probe: ImageProbe {
                format: "unknown".to_string(),
                width: None,
                height: None,
            },
            unknown_fields,
            notes,
        };
    };

    if let Some(extension_format) = image_format_for_extension(extension) {
        if extension_format != detected_format && detected_format != "svg" {
            notes.push(format!(
                "扩展名提示图片格式为 {extension_format}，实际文件头为 {detected_format}"
            ));
        }
    }

    let (width, height) = match dims {
        Some((width, height)) => (Some(width), Some(height)),
        None => {
            unknown_fields.extend(["width", "height"].map(String::from));
            if detected_format == "svg" {
                notes.push("SVG 为文本矢量图，未解析 width/height 属性或 viewBox".into());
            } else {
                notes.push(format!(
                    "已识别 {detected_format} 文件头，但未能解析宽高（文件可能截断或损坏）"
                ));
            }
            (None, None)
        }
    };

    ImageParse {
        probe: ImageProbe {
            format: detected_format.to_string(),
            width,
            height,
        },
        unknown_fields,
        notes,
    }
}
