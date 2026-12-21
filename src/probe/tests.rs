//! Offline tests for the Probe module. All fixtures are synthetic except the
//! optional `/bin/ls` check, which is skipped when the file is unavailable.

use super::parsers::MAX_ZIP_ENTRIES;
use super::*;
use crate::types::{FileReject, MaterialKind};
use std::path::Path;

const MAX: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Fixture builders
// ---------------------------------------------------------------------------

fn classified(name: &str, bytes: &[u8]) -> ClassifiedFile {
    classify_file(name, bytes, MAX)
        .unwrap_or_else(|error| panic!("classify {name} failed: {error:?}"))
}

fn expect_reject(name: &str, bytes: &[u8], max: usize) -> FileReject {
    classify_file(name, bytes, max).expect_err("upload should be rejected")
}

fn probe_bytes(name: &str, bytes: &[u8]) -> ProbeResult {
    let file = classified(name, bytes);
    probe_material(&ProbeInput {
        material_id: "mat_test_1",
        filename: &file.filename,
        kind: file.kind,
        mime: &file.mime,
        bytes: &file.bytes,
        target: None,
        provided_info: Vec::new(),
    })
}

fn probe_with_info(name: &str, bytes: &[u8], target: Option<&str>, info: &[&str]) -> ProbeResult {
    let file = classified(name, bytes);
    let provided_info: Vec<String> = info.iter().map(|value| value.to_string()).collect();
    probe_material(&ProbeInput {
        material_id: "mat_test_1",
        filename: &file.filename,
        kind: file.kind,
        mime: &file.mime,
        bytes: &file.bytes,
        target,
        provided_info,
    })
}

fn put_u16_le(buf: &mut [u8], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32_le(buf: &mut [u8], offset: usize, value: u32) {
    buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn push_u16_le(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u32_le(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u64_le(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

/// Build a minimal ELF header (64 bytes; the 32-bit layout uses the same
/// offsets for the fields under test).
fn elf_header(class: u8, data: u8, elf_type: u16, machine: u16, entry: u64) -> Vec<u8> {
    let big = data == 2;
    let mut bytes = vec![0u8; 64];
    bytes[0..4].copy_from_slice(b"\x7fELF");
    bytes[4] = class;
    bytes[5] = data;
    bytes[6] = 1;
    let write_u16 = |buf: &mut [u8], offset: usize, value: u16| {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        buf[offset..offset + 2].copy_from_slice(&raw);
    };
    let write_u32 = |buf: &mut [u8], offset: usize, value: u32| {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        buf[offset..offset + 4].copy_from_slice(&raw);
    };
    let write_u64 = |buf: &mut [u8], offset: usize, value: u64| {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        buf[offset..offset + 8].copy_from_slice(&raw);
    };
    write_u16(&mut bytes, 16, elf_type);
    write_u16(&mut bytes, 18, machine);
    write_u32(&mut bytes, 20, 1);
    if class == 1 {
        write_u32(&mut bytes, 24, entry as u32);
    } else {
        write_u64(&mut bytes, 24, entry);
    }
    bytes
}

struct ZipEntryFixture<'a> {
    name: &'a str,
    data: &'a [u8],
    encrypted: bool,
}

fn make_zip(entries: &[ZipEntryFixture<'_>]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for entry in entries {
        let local_offset = out.len() as u32;
        let name = entry.name.as_bytes();
        let flags: u16 = if entry.encrypted { 0x0001 } else { 0 };
        out.extend_from_slice(b"PK\x03\x04");
        push_u16_le(&mut out, 20);
        push_u16_le(&mut out, flags);
        push_u16_le(&mut out, 0);
        push_u16_le(&mut out, 0);
        push_u16_le(&mut out, 0);
        push_u32_le(&mut out, 0);
        push_u32_le(&mut out, entry.data.len() as u32);
        push_u32_le(&mut out, entry.data.len() as u32);
        push_u16_le(&mut out, name.len() as u16);
        push_u16_le(&mut out, 0);
        out.extend_from_slice(name);
        out.extend_from_slice(entry.data);

        central.extend_from_slice(b"PK\x01\x02");
        push_u16_le(&mut central, 20);
        push_u16_le(&mut central, 20);
        push_u16_le(&mut central, flags);
        push_u16_le(&mut central, 0);
        push_u16_le(&mut central, 0);
        push_u16_le(&mut central, 0);
        push_u32_le(&mut central, 0);
        push_u32_le(&mut central, entry.data.len() as u32);
        push_u32_le(&mut central, entry.data.len() as u32);
        push_u16_le(&mut central, name.len() as u16);
        push_u16_le(&mut central, 0);
        push_u16_le(&mut central, 0);
        push_u16_le(&mut central, 0);
        push_u16_le(&mut central, 0);
        push_u32_le(&mut central, 0);
        push_u32_le(&mut central, local_offset);
        central.extend_from_slice(name);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, entries.len() as u16);
    push_u16_le(&mut out, entries.len() as u16);
    push_u32_le(&mut out, cd_size);
    push_u32_le(&mut out, cd_offset);
    push_u16_le(&mut out, 0);
    out
}

/// A one-entry ZIP64 archive (ZIP64 EOCD + locator + sentinel classic EOCD).
fn make_zip64_single(name: &str, data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let local_offset = out.len() as u64;
    let name_bytes = name.as_bytes();
    out.extend_from_slice(b"PK\x03\x04");
    push_u16_le(&mut out, 45);
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0);
    push_u32_le(&mut out, 0);
    push_u32_le(&mut out, data.len() as u32);
    push_u32_le(&mut out, data.len() as u32);
    push_u16_le(&mut out, name_bytes.len() as u16);
    push_u16_le(&mut out, 0);
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);

    let mut central: Vec<u8> = Vec::new();
    central.extend_from_slice(b"PK\x01\x02");
    push_u16_le(&mut central, 45);
    push_u16_le(&mut central, 45);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u32_le(&mut central, 0);
    push_u32_le(&mut central, data.len() as u32);
    push_u32_le(&mut central, data.len() as u32);
    push_u16_le(&mut central, name_bytes.len() as u16);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u16_le(&mut central, 0);
    push_u32_le(&mut central, 0);
    push_u32_le(&mut central, local_offset as u32);
    central.extend_from_slice(name_bytes);

    let cd_offset = out.len() as u64;
    let cd_size = central.len() as u64;
    out.extend_from_slice(&central);

    let z64_eocd_offset = out.len() as u64;
    out.extend_from_slice(b"PK\x06\x06");
    push_u64_le(&mut out, 44);
    push_u16_le(&mut out, 45);
    push_u16_le(&mut out, 45);
    push_u32_le(&mut out, 0);
    push_u32_le(&mut out, 0);
    push_u64_le(&mut out, 1);
    push_u64_le(&mut out, 1);
    push_u64_le(&mut out, cd_size);
    push_u64_le(&mut out, cd_offset);

    out.extend_from_slice(b"PK\x06\x07");
    push_u32_le(&mut out, 0);
    push_u64_le(&mut out, z64_eocd_offset);
    push_u32_le(&mut out, 1);

    out.extend_from_slice(b"PK\x05\x06");
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0);
    push_u16_le(&mut out, 0xffff);
    push_u16_le(&mut out, 0xffff);
    push_u32_le(&mut out, 0xffff_ffff);
    push_u32_le(&mut out, 0xffff_ffff);
    push_u16_le(&mut out, 0);
    out
}

fn make_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&[0u8; 4]); // CRC placeholder: not validated
    out
}

fn make_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    out.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&[0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

fn make_gif(width: u16, height: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out
}

fn make_bmp(width: i32, height: i32) -> Vec<u8> {
    let mut out = vec![0u8; 54];
    out[0..2].copy_from_slice(b"BM");
    put_u32_le(&mut out, 2, 54);
    put_u32_le(&mut out, 10, 54);
    put_u32_le(&mut out, 14, 40);
    put_u32_le(&mut out, 18, width as u32);
    put_u32_le(&mut out, 22, height as u32);
    put_u16_le(&mut out, 26, 1);
    put_u16_le(&mut out, 28, 24);
    out
}

fn make_webp_vp8x(width: u32, height: u32) -> Vec<u8> {
    let w = width - 1;
    let h = height - 1;
    let payload = [
        0u8,
        0,
        0,
        0,
        (w & 0xff) as u8,
        ((w >> 8) & 0xff) as u8,
        ((w >> 16) & 0xff) as u8,
        (h & 0xff) as u8,
        ((h >> 8) & 0xff) as u8,
        ((h >> 16) & 0xff) as u8,
    ];
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + 8 + payload.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8X");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn make_webp_vp8l(width: u32, height: u32) -> Vec<u8> {
    let bits = (width - 1) | ((height - 1) << 14);
    let mut payload = vec![0x2f];
    payload.extend_from_slice(&bits.to_le_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((4 + 8 + payload.len()) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

fn make_ico(width: u8, height: u8) -> Vec<u8> {
    let mut out = vec![0u8; 22];
    out[0..4].copy_from_slice(&[0, 0, 1, 0]);
    put_u16_le(&mut out, 4, 1);
    out[6] = width;
    out[7] = height;
    out
}

fn make_tiff(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"II*\0");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    // Tag 256 (ImageWidth), LONG, count 1.
    out.extend_from_slice(&256u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    // Tag 257 (ImageLength), LONG, count 1.
    out.extend_from_slice(&257u16.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn make_pcap() -> Vec<u8> {
    let mut out = vec![0u8; 24];
    out[0..4].copy_from_slice(&[0xd4, 0xc3, 0xb2, 0xa1]);
    put_u16_le(&mut out, 4, 2);
    put_u16_le(&mut out, 6, 4);
    put_u32_le(&mut out, 16, 65535);
    put_u32_le(&mut out, 20, 1);
    out
}

fn make_pcapng() -> Vec<u8> {
    let mut out = vec![0u8; 28];
    out[0..4].copy_from_slice(&[0x0a, 0x0d, 0x0d, 0x0a]);
    out[4..8].copy_from_slice(&28u32.to_le_bytes());
    out[8..12].copy_from_slice(&[0x4d, 0x3c, 0x2b, 0x1a]);
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&0u16.to_le_bytes());
    out[16..24].copy_from_slice(&(-1i64).to_le_bytes());
    out[24..28].copy_from_slice(&28u32.to_le_bytes());
    out
}

fn make_pe() -> Vec<u8> {
    let mut out = vec![0u8; 0x48];
    out[0..2].copy_from_slice(b"MZ");
    put_u32_le(&mut out, 0x3c, 0x40);
    out[0x40..0x44].copy_from_slice(b"PE\0\0");
    out
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

#[test]
fn supported_extensions_are_sorted_unique_and_cover_ctf_materials() {
    let extensions = supported_extensions();
    let mut sorted = extensions.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        extensions, sorted,
        "supported_extensions must be sorted + deduped"
    );

    let required = [
        // Text / source.
        "txt", "md", "log", "csv", "json", "xml", "yaml", "yml", "html", "htm", "py", "c", "h",
        "cpp", "hpp", "java", "js", "ts", "sh", "rb", "go", "rs", "php", "sql", "ini", "conf",
        "toml", "bat", "ps1", "asm", "s", "lst", "pem", "pub", // Binary / executable.
        "bin", "exe", "elf", "so", "dll", "o", "class", "wasm", "apk", "jar", "deb", "rpm",
        // Archives.
        "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", // Images.
        "png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", // Documents.
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
        // Traffic and other common artifacts.
        "pcap", "pcapng", "pyc", "db", "sqlite", "dmp", "mem", "img", "iso", "rom",
    ];
    for extension in required {
        assert!(
            extensions.iter().any(|item| item == extension),
            "missing supported extension: {extension}"
        );
    }
    assert!(
        extensions.iter().any(|item| item == "apk"),
        "APK must be supported for mobile challenges"
    );

    // The advertised set and the classifier's table must be the same set.
    let mut table: Vec<String> = EXT_SPECS.iter().map(|spec| spec.ext.to_string()).collect();
    table.sort();
    let before = table.len();
    table.dedup();
    assert_eq!(before, table.len(), "duplicate extension in EXT_SPECS");
    assert_eq!(table, extensions);

    // Every advertised extension is accepted with non-empty content and maps to
    // the kind the table declares (the classifier never disagrees with itself).
    for extension in &extensions {
        let name = format!("sample.{extension}");
        let file = classify_file(&name, b"sample payload", MAX)
            .unwrap_or_else(|error| panic!("advertised extension {extension} rejected: {error:?}"));
        let spec = lookup_extension(extension).expect("spec exists");
        assert_eq!(file.kind, spec.kind, "kind mismatch for .{extension}");
        assert_eq!(
            file.filename, name,
            "filename should only be normalized, not rewritten"
        );
    }
}

#[test]
fn classify_rejects_invalid_filename() {
    for name in ["../..", "", "   ", "bad\u{0}name.txt", "line\nbreak.txt"] {
        let error = expect_reject(name, b"hello", MAX);
        assert_eq!(error.code, "invalid_filename", "name={name:?}");
        assert!(!error.message.is_empty());
    }
}

#[test]
fn classify_rejects_empty_file_with_ec10_message() {
    let error = expect_reject("empty.txt", b"", MAX);
    assert_eq!(error.code, "empty_file");
    assert_eq!(error.message, "不能上传空文件");
}

#[test]
fn classify_rejects_file_over_limit_with_size_and_limit_in_message() {
    let error = expect_reject("big.txt", b"0123456789A", 10);
    assert_eq!(error.code, "file_too_large");
    assert!(
        error.message.contains("11"),
        "missing actual size: {}",
        error.message
    );
    assert!(
        error.message.contains("10"),
        "missing limit: {}",
        error.message
    );
    // Exactly at the limit is accepted.
    let file = classify_file("limit.txt", b"0123456789", 10).expect("at limit should pass");
    assert_eq!(file.bytes.len(), 10);
}

#[test]
fn classify_rejects_unknown_text_format_but_accepts_known_magic() {
    let error = expect_reject("notes.xyz", b"alpha beta alpha\n", MAX);
    assert_eq!(error.code, "unknown_format");
    assert!(
        error.message.contains("不支持的附件格式"),
        "message must contain EC-10 wording: {}",
        error.message
    );
    assert!(
        error.message.contains("支持的类型"),
        "message must hint supported types: {}",
        error.message
    );
    assert!(
        error.message.contains("txt"),
        "message should list example extensions: {}",
        error.message
    );

    // No extension + plain text is also unknown.
    let error = expect_reject("README", b"just some text\n", MAX);
    assert_eq!(error.code, "unknown_format");

    // Unknown extension with known magic is accepted with the magic kind.
    let elf = elf_header(2, 1, 2, 62, 0x401000);
    let file = classified("notes.xyz", &elf);
    assert_eq!(file.kind, MaterialKind::Elf);
    assert_eq!(file.mime, "application/x-elf");
    assert_eq!(file.filename, "notes.xyz");

    // ... but unknown binary garbage is still rejected.
    let error = expect_reject("mystery.dat", &[0x01, 0x02, 0x03, 0x04, 0x05], MAX);
    assert_eq!(error.code, "unknown_format");
}

#[test]
fn classify_maps_required_extensions_to_expected_kinds() {
    let cases: &[(&str, MaterialKind)] = &[
        ("a.txt", MaterialKind::Text),
        ("a.py", MaterialKind::Text),
        ("a.json", MaterialKind::Text),
        ("a.pem", MaterialKind::Text),
        ("a.elf", MaterialKind::Elf),
        ("a.so", MaterialKind::Elf),
        ("a.zip", MaterialKind::Archive),
        ("a.tar", MaterialKind::Archive),
        ("a.gz", MaterialKind::Archive),
        ("a.apk", MaterialKind::Archive),
        ("a.jar", MaterialKind::Archive),
        ("a.png", MaterialKind::Image),
        ("a.jpg", MaterialKind::Image),
        ("a.jpeg", MaterialKind::Image),
        ("a.gif", MaterialKind::Image),
        ("a.bmp", MaterialKind::Image),
        ("a.webp", MaterialKind::Image),
        ("a.pdf", MaterialKind::Pdf),
        ("a.bin", MaterialKind::Binary),
        ("a.exe", MaterialKind::Binary),
        ("a.dll", MaterialKind::Binary),
        ("a.o", MaterialKind::Binary),
        ("a.class", MaterialKind::Binary),
        ("a.wasm", MaterialKind::Binary),
        ("a.doc", MaterialKind::Document),
        ("a.docx", MaterialKind::Document),
        ("a.xlsx", MaterialKind::Document),
        ("a.pptx", MaterialKind::Document),
        ("a.pcap", MaterialKind::Other),
        ("a.pcapng", MaterialKind::Other),
        ("a.pyc", MaterialKind::Other),
        ("a.db", MaterialKind::Other),
        ("a.sqlite", MaterialKind::Other),
        ("a.dmp", MaterialKind::Other),
        ("a.mem", MaterialKind::Other),
        ("a.img", MaterialKind::Other),
        ("a.iso", MaterialKind::Other),
        ("a.rom", MaterialKind::Other),
    ];
    for (name, expected) in cases {
        let file = classify_file(name, b"some sample bytes", MAX)
            .unwrap_or_else(|error| panic!("{name} rejected: {error:?}"));
        assert_eq!(file.kind, *expected, "kind mismatch for {name}");
    }

    // Extension matching is case-insensitive and returned lowercase.
    let file = classified("REPORT.PNG", b"not really a png");
    assert_eq!(file.kind, MaterialKind::Image);
    assert_eq!(file.filename, "REPORT.PNG");
    assert_eq!(
        probe_bytes("REPORT.PNG", b"not really a png")
            .extension
            .as_deref(),
        Some("png")
    );
}

#[test]
fn classify_sniffs_unknown_extensions_by_magic() {
    let cases: &[(&str, Vec<u8>, MaterialKind, &str)] = &[
        (
            "blob.dat",
            elf_header(2, 1, 2, 62, 0x401000),
            MaterialKind::Elf,
            "application/x-elf",
        ),
        (
            "blob.dat",
            make_png(10, 20),
            MaterialKind::Image,
            "image/png",
        ),
        (
            "blob.dat",
            make_jpeg(10, 20),
            MaterialKind::Image,
            "image/jpeg",
        ),
        (
            "blob.dat",
            make_gif(10, 20),
            MaterialKind::Image,
            "image/gif",
        ),
        (
            "blob.dat",
            make_bmp(10, 20),
            MaterialKind::Image,
            "image/bmp",
        ),
        (
            "blob.dat",
            make_webp_vp8x(10, 20),
            MaterialKind::Image,
            "image/webp",
        ),
        (
            "blob.dat",
            make_pdf_bytes(false),
            MaterialKind::Pdf,
            "application/pdf",
        ),
        (
            "blob.dat",
            make_zip(&[ZipEntryFixture {
                name: "a.txt",
                data: b"hi",
                encrypted: false,
            }]),
            MaterialKind::Archive,
            "application/zip",
        ),
        (
            "blob.dat",
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00".to_vec(),
            MaterialKind::Archive,
            "application/gzip",
        ),
        (
            "blob.dat",
            b"7z\xbc\xaf\x27\x1c\x00\x04".to_vec(),
            MaterialKind::Archive,
            "application/x-7z-compressed",
        ),
        (
            "blob.dat",
            b"Rar!\x1a\x07\x00\x00".to_vec(),
            MaterialKind::Archive,
            "application/vnd.rar",
        ),
        (
            "blob.dat",
            b"BZh91AY&SY".to_vec(),
            MaterialKind::Archive,
            "application/x-bzip2",
        ),
        (
            "blob.dat",
            vec![0xfd, b'7', b'z', b'X', b'Z', 0x00, 0x00],
            MaterialKind::Archive,
            "application/x-xz",
        ),
        (
            "blob.dat",
            vec![0x00, b'a', b's', b'm', 1, 0, 0, 0],
            MaterialKind::Binary,
            "application/wasm",
        ),
        (
            "blob.dat",
            make_pcap(),
            MaterialKind::Other,
            "application/vnd.tcpdump.pcap",
        ),
        (
            "blob.dat",
            make_pcapng(),
            MaterialKind::Other,
            "application/x-pcapng",
        ),
        (
            "blob.dat",
            make_pe(),
            MaterialKind::Binary,
            "application/vnd.microsoft.portable-executable",
        ),
        (
            "blob.dat",
            b"SQLite format 3\0rest".to_vec(),
            MaterialKind::Other,
            "application/vnd.sqlite3",
        ),
        (
            "blob.dat",
            make_tiff(10, 20),
            MaterialKind::Image,
            "image/tiff",
        ),
        (
            "blob.dat",
            make_ico(32, 16),
            MaterialKind::Image,
            "image/x-icon",
        ),
        (
            "blob.dat",
            b"dex\n035\0rest".to_vec(),
            MaterialKind::Binary,
            "application/vnd.android.dex",
        ),
        (
            "blob.dat",
            vec![0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0],
            MaterialKind::Binary,
            "application/x-mach-binary",
        ),
    ];
    for (name, bytes, expected_kind, expected_mime) in cases {
        let file = classify_file(name, bytes, MAX)
            .unwrap_or_else(|error| panic!("magic sniff failed for {expected_mime}: {error:?}"));
        assert_eq!(file.kind, *expected_kind, "kind for {expected_mime}");
        assert_eq!(file.mime, *expected_mime, "mime for {expected_mime}");
    }

    // No extension at all also uses magic.
    let file = classified("challenge", &make_png(1, 1));
    assert_eq!(file.kind, MaterialKind::Image);
    assert_eq!(file.filename, "challenge");
}

#[test]
fn classify_refines_text_and_binary_extensions_by_content() {
    // Binary payloads disguised with a text extension are sniffed by magic.
    let elf = elf_header(2, 1, 3, 62, 0x401000);
    assert_eq!(classified("disguised.txt", &elf).kind, MaterialKind::Elf);
    assert_eq!(
        classified("disguised.md", &make_png(3, 4)).kind,
        MaterialKind::Image
    );
    assert_eq!(
        classified("disguised.log", &make_zip(&[])).kind,
        MaterialKind::Archive
    );
    assert_eq!(
        classified("disguised.txt", b"%PDF-1.4\n%%EOF\n").kind,
        MaterialKind::Pdf
    );

    // NUL-laden garbage without magic becomes Binary.
    assert_eq!(
        classified("garbage.txt", &[0x00, 0x01, 0x02, 0x03, 0xff, 0x00]).kind,
        MaterialKind::Binary
    );

    // Printable non-UTF-8 bytes (GBK "你好") remain Text and probe reports the
    // encoding as unknown instead of panicking or guessing.
    let gbk = b"\xc4\xe3\xba\xc3";
    let file = classified("gbk.txt", gbk);
    assert_eq!(file.kind, MaterialKind::Text);
    let result = probe_bytes("gbk.txt", gbk);
    assert!(result.encoding.is_none());
    assert!(result.text.is_none());
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "encoding"));
    assert!(result.unknown_fields.iter().any(|field| field == "text"));

    // Binary extensions are refined when the content is clearly ELF/PNG/ZIP/PDF.
    assert_eq!(classified("challenge.bin", &elf).kind, MaterialKind::Elf);
    assert_eq!(
        classified("challenge.bin", &make_png(5, 6)).kind,
        MaterialKind::Image
    );
    assert_eq!(
        classified("challenge.exe", &make_zip(&[])).kind,
        MaterialKind::Archive
    );
    assert_eq!(
        classified("challenge.bin", b"%PDF-1.7\n").kind,
        MaterialKind::Pdf
    );
    // A plain binary stays Binary.
    assert_eq!(
        classified("challenge.bin", &[0xde, 0xad, 0xbe, 0xef]).kind,
        MaterialKind::Binary
    );
    // A PE executable stays Binary.
    assert_eq!(
        classified("tool.exe", &make_pe()).kind,
        MaterialKind::Binary
    );
    // Known non-text extensions are trusted even when the header disagrees.
    assert_eq!(
        classified("fake.png", b"plain text").kind,
        MaterialKind::Image
    );
}

// ---------------------------------------------------------------------------
// Text probing
// ---------------------------------------------------------------------------

#[test]
fn probe_demo_text_preserves_trailing_newline_and_interaction() {
    let bytes = b"alpha\nbeta\nalpha\n";
    let result = probe_with_info(
        "dir/input.txt",
        bytes,
        Some("找出 alpha 出现次数并给出 flag"),
        &["flag 格式：flag{...}", "可执行文件端口 8080"],
    );

    assert_eq!(result.material_version_id, "mat_test_1");
    assert_eq!(
        result.filename, "input.txt",
        "filename must be normalized to basename"
    );
    assert_eq!(result.size, 17);
    assert_eq!(result.sha256, util::sha256_hex(bytes));
    assert_eq!(result.kind, MaterialKind::Text);
    assert_eq!(result.mime, "text/plain");
    assert_eq!(result.extension.as_deref(), Some("txt"));
    assert_eq!(result.encoding.as_deref(), Some("ascii"));
    assert!(result.elf.is_none() && result.archive.is_none() && result.pdf.is_none());
    assert!(result.image.is_none());

    let text = result.text.as_ref().expect("text stats");
    assert_eq!(
        text.line_count, 3,
        "trailing newline must not add a fourth line"
    );
    assert_eq!(text.char_count, 17);
    assert_eq!(text.word_count, 3);
    assert!(text.utf8);
    assert!((text.printable_ratio - 1.0).abs() < f64::EPSILON);

    let interaction = result.interaction.as_ref().expect("interaction recorded");
    assert_eq!(interaction.target, "找出 alpha 出现次数并给出 flag");
    assert_eq!(
        interaction.provided_info,
        vec![
            "flag 格式：flag{...}".to_string(),
            "可执行文件端口 8080".to_string()
        ]
    );
    assert!(result.unknown_fields.is_empty());
    assert!(
        result.notes.is_empty(),
        "unexpected notes: {:?}",
        result.notes
    );
}

#[test]
fn probe_text_line_count_without_trailing_newline_and_empty_direct_input() {
    let result = probe_bytes("two.txt", b"alpha\nbeta");
    assert_eq!(result.text.expect("stats").line_count, 2);

    let result = probe_bytes("crlf.txt", b"a\r\nb\r\n");
    assert_eq!(result.text.expect("stats").line_count, 2);

    // Direct probe_material call with empty bytes must not panic (uploads normally
    // reject empty files earlier).
    let result = probe_material(&ProbeInput {
        material_id: "mat_empty",
        filename: "empty.txt",
        kind: MaterialKind::Text,
        mime: "",
        bytes: b"",
        target: None,
        provided_info: Vec::new(),
    });
    let text = result.text.expect("empty text stats");
    assert_eq!(text.line_count, 0);
    assert_eq!(text.char_count, 0);
    assert_eq!(text.word_count, 0);
    assert_eq!(
        result.mime, "text/plain",
        "empty mime should fall back to a default"
    );
    assert_eq!(result.encoding.as_deref(), Some("ascii"));
}

#[test]
fn probe_text_detects_utf8_bom_and_utf16_encodings() {
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend_from_slice("hello\nworld\n".as_bytes());
    let result = probe_bytes("bom.txt", &bom);
    assert_eq!(result.encoding.as_deref(), Some("utf-8-bom"));
    let text = result.text.expect("stats");
    assert_eq!(text.line_count, 2);
    assert_eq!(
        text.char_count, 12,
        "BOM must not be counted as a character"
    );
    assert_eq!(text.word_count, 2);
    assert!(text.utf8);
    assert!(result.notes.iter().any(|note| note.contains("BOM")));

    // UTF-16LE "hi\n"
    let mut le = vec![0xff, 0xfe];
    for unit in "hi\n".encode_utf16() {
        le.extend_from_slice(&unit.to_le_bytes());
    }
    let result = probe_bytes("le.txt", &le);
    assert_eq!(result.encoding.as_deref(), Some("utf-16le"));
    let text = result.text.expect("stats");
    assert_eq!(text.line_count, 1);
    assert_eq!(text.char_count, 3);
    assert_eq!(text.word_count, 1);
    assert!(!text.utf8, "raw bytes are UTF-16, not UTF-8");
    assert!(result.notes.iter().any(|note| note.contains("UTF-16")));

    // UTF-16BE "a\nb\n"
    let mut be = vec![0xfe, 0xff];
    for unit in "a\nb\n".encode_utf16() {
        be.extend_from_slice(&unit.to_be_bytes());
    }
    let result = probe_bytes("be.txt", &be);
    assert_eq!(result.encoding.as_deref(), Some("utf-16be"));
    let text = result.text.expect("stats");
    assert_eq!(text.line_count, 2);
    assert_eq!(text.char_count, 4);
    assert_eq!(text.word_count, 2);
    assert!(!text.utf8);

    // Non-BOM UTF-8 with CJK is still UTF-8 and counts characters, not bytes.
    let result = probe_bytes("cjk.txt", "你好\n世界\n".as_bytes());
    assert_eq!(result.encoding.as_deref(), Some("utf-8"));
    let text = result.text.expect("stats");
    assert_eq!(text.line_count, 2);
    assert_eq!(text.char_count, 6, "两个汉字各算一个字符，加两个换行");
    assert!(text.utf8);
}

#[test]
fn probe_undecodable_text_reports_unknown_encoding_without_panicking() {
    // Lone UTF-16 surrogate / odd length.
    let odd = vec![0xff, 0xfe, 0x41];
    let result = probe_bytes("odd.txt", &odd);
    assert_eq!(result.kind, MaterialKind::Text);
    assert!(result.encoding.is_none());
    assert!(result.text.is_none());
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "encoding"));
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("无法可靠解码")));

    // Not UTF-8, no BOM.
    let raw = b"\xff\xff\xff\xff";
    let result = probe_bytes("raw.txt", raw);
    assert!(result.encoding.is_none());
    assert!(result.text.is_none());
    assert!(result.unknown_fields.iter().any(|field| field == "text"));

    // UTF-32 BOM: recognized as text but not decoded; never guessed.
    let mut utf32 = vec![0xff, 0xfe, 0x00, 0x00];
    for ch in "abcd".chars() {
        utf32.extend_from_slice(&(ch as u32).to_le_bytes());
    }
    let result = probe_bytes("utf32.txt", &utf32);
    assert_eq!(result.kind, MaterialKind::Text);
    assert!(result.encoding.is_none());
    assert!(result.notes.iter().any(|note| note.contains("UTF-32")));
}

#[test]
fn probe_interaction_only_when_target_is_provided() {
    let result = probe_with_info("demo.txt", b"alpha\n", None, &["端口 8080"]);
    assert!(result.interaction.is_none());
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("缺少目标") || note.contains("target")));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "interaction.target"));

    let result = probe_with_info("demo.txt", b"alpha\n", Some("读取 flag"), &[]);
    let interaction = result.interaction.expect("interaction");
    assert_eq!(interaction.target, "读取 flag");
    assert!(interaction.provided_info.is_empty());
}

// ---------------------------------------------------------------------------
// ELF probing
// ---------------------------------------------------------------------------

#[test]
fn probe_elf_64_and_32_bit_headers() {
    let bytes = elf_header(2, 1, 3, 62, 0x401000);
    let file = classified("challenge.elf", &bytes);
    assert_eq!(file.kind, MaterialKind::Elf);
    assert_eq!(file.mime, "application/x-elf");
    let result = probe_bytes("challenge.elf", &bytes);
    let elf = result.elf.expect("elf parsed");
    assert_eq!(elf.class, "ELF64");
    assert_eq!(elf.endianness, "little");
    assert_eq!(elf.elf_type, "ET_DYN");
    assert_eq!(elf.machine, "x86-64");
    assert_eq!(elf.entry, 0x401000);
    assert_eq!(elf.stripped, None);
    for field in ["stripped", "compiler", "packer"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}: {:?}",
            result.unknown_fields
        );
    }
    assert!(result.notes.iter().any(|note| note.contains("stripped")));

    // 32-bit big-endian ARM executable.
    let bytes = elf_header(1, 2, 2, 40, 0x8000);
    let result = probe_bytes("arm.elf", &bytes);
    let elf = result.elf.expect("elf parsed");
    assert_eq!(elf.class, "ELF32");
    assert_eq!(elf.endianness, "big");
    assert_eq!(elf.elf_type, "ET_EXEC");
    assert_eq!(elf.machine, "ARM");
    assert_eq!(elf.entry, 0x8000);

    // Common e_machine mappings.
    let machines = [
        (3u16, "x86"),
        (8, "MIPS"),
        (20, "PowerPC"),
        (62, "x86-64"),
        (183, "AArch64"),
        (243, "RISC-V"),
    ];
    for (number, expected) in machines {
        let bytes = elf_header(2, 1, 2, number, 0x1000);
        let result = probe_bytes("m.elf", &bytes);
        assert_eq!(
            result.elf.expect("elf").machine,
            expected,
            "e_machine={number}"
        );
    }
}

#[test]
fn probe_elf_keeps_unknown_machine_number_and_handles_truncation() {
    // Unknown e_machine preserves the raw number and marks the field unknown.
    let bytes = elf_header(2, 1, 2, 0x1234, 0x1000);
    let result = probe_bytes("unknown.elf", &bytes);
    let elf = result.elf.expect("elf");
    assert_eq!(elf.machine, "unknown(0x1234)");
    assert!(result.unknown_fields.iter().any(|field| field == "machine"));
    assert!(result.notes.iter().any(|note| note.contains("0x1234")));

    // Unknown e_type preserves the raw number.
    let bytes = elf_header(2, 1, 0x7777, 62, 0x1000);
    let result = probe_bytes("weird.elf", &bytes);
    let elf = result.elf.expect("elf");
    assert_eq!(elf.elf_type, "unknown(0x7777)");
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "elf_type"));

    // Invalid EI_DATA: endianness unknown, no fabricated multi-byte values.
    let bytes = elf_header(2, 0, 2, 62, 0x1000);
    let result = probe_bytes("bad-endian.elf", &bytes);
    let elf = result.elf.expect("elf");
    assert_eq!(elf.endianness, "unknown");
    assert_eq!(elf.entry, 0);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "endianness"));
    assert!(result.unknown_fields.iter().any(|field| field == "entry"));

    // Truncated after e_ident: class/endianness can still be reported.
    let full = elf_header(2, 1, 2, 62, 0x1000);
    let result = probe_bytes("truncated.elf", &full[..16]);
    let elf = result.elf.expect("partial elf");
    assert_eq!(elf.class, "ELF64");
    assert_eq!(elf.endianness, "little");
    assert_eq!(elf.elf_type, "unknown");
    assert_eq!(elf.machine, "unknown");
    assert_eq!(elf.entry, 0);
    for field in [
        "elf_type", "machine", "entry", "stripped", "compiler", "packer",
    ] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing {field}"
        );
    }

    // Too short for even e_ident: no ElfProbe is fabricated.
    let result = probe_bytes("tiny.elf", &full[..4]);
    assert!(result.elf.is_none());
    assert!(result.unknown_fields.iter().any(|field| field == "class"));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "stripped"));

    // Non-ELF content under an .elf extension.
    let result = probe_bytes("fake.elf", b"definitely not an elf");
    assert!(result.elf.is_none());
    assert!(result.notes.iter().any(|note| note.contains("ELF")));
}

#[test]
fn probe_real_bin_ls_if_available() {
    let path = Path::new("/bin/ls");
    let Ok(bytes) = std::fs::read(path) else {
        return; // environment without /bin/ls: skip
    };
    if !bytes.starts_with(b"\x7fELF") {
        return; // e.g. a wrapper script: nothing ELF to verify here
    }
    let file = classified("ls", &bytes);
    assert_eq!(
        file.kind,
        MaterialKind::Elf,
        "ELF magic must be sniffed without extension"
    );
    let result = probe_bytes("ls", &bytes);
    let elf = result.elf.expect("real ELF header parsed");
    assert!(
        elf.class == "ELF64" || elf.class == "ELF32",
        "unexpected class {}",
        elf.class
    );
    assert!(
        elf.endianness == "little" || elf.endianness == "big",
        "unexpected endianness {}",
        elf.endianness
    );
    assert_ne!(elf.entry, 0);
    assert!(
        !elf.machine.starts_with("unknown("),
        "host ELF machine should be mapped: {}",
        elf.machine
    );
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "stripped"));
    assert!(result.extension.is_none());
}

// ---------------------------------------------------------------------------
// ZIP / archive probing
// ---------------------------------------------------------------------------

#[test]
fn probe_zip_lists_entries_sizes_and_encryption_flags() {
    let bytes = make_zip(&[
        ZipEntryFixture {
            name: "flag.txt",
            data: b"flag{test}",
            encrypted: false,
        },
        ZipEntryFixture {
            name: "secret.bin",
            data: b"abc",
            encrypted: true,
        },
    ]);
    let file = classified("challenge.zip", &bytes);
    assert_eq!(file.kind, MaterialKind::Archive);
    assert_eq!(file.mime, "application/zip");

    let result = probe_bytes("challenge.zip", &bytes);
    let archive = result.archive.as_ref().expect("archive");
    assert_eq!(archive.format, "zip");
    assert_eq!(archive.entry_count, 2);
    assert!(!archive.truncated);
    assert_eq!(archive.encrypted, Some(true), "one entry is encrypted");
    assert_eq!(archive.entries.len(), 2);
    assert_eq!(archive.entries[0].name, "flag.txt");
    assert_eq!(archive.entries[0].compressed_size, Some(10));
    assert_eq!(archive.entries[0].uncompressed_size, Some(10));
    assert_eq!(archive.entries[0].encrypted, Some(false));
    assert_eq!(archive.entries[1].name, "secret.bin");
    assert_eq!(archive.entries[1].compressed_size, Some(3));
    assert_eq!(archive.entries[1].encrypted, Some(true));
    assert!(
        result.unknown_fields.is_empty(),
        "complete ZIP should have no unknowns: {:?}",
        result.unknown_fields
    );
    assert!(
        result.notes.is_empty(),
        "unexpected notes: {:?}",
        result.notes
    );
    // No raw data is echoed into metadata.
    let serialized = serde_json::to_string(&result).expect("serialize");
    assert!(!serialized.contains("flag{test}"));
}

#[test]
fn probe_zip_plain_archive_is_not_encrypted() {
    let bytes = make_zip(&[ZipEntryFixture {
        name: "readme.md",
        data: b"hello",
        encrypted: false,
    }]);
    let result = probe_bytes("plain.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.encrypted, Some(false));
    assert_eq!(archive.entries[0].encrypted, Some(false));
    assert!(result.unknown_fields.is_empty());
}

#[test]
fn probe_zip_handles_comments_and_trailing_data() {
    // Standard EOCD comment: comment_len is patched and the comment appended.
    let mut bytes = make_zip(&[ZipEntryFixture {
        name: "a.txt",
        data: b"hi",
        encrypted: false,
    }]);
    let eocd_pos = bytes.len() - 22;
    bytes[eocd_pos + 20..eocd_pos + 22].copy_from_slice(&5u16.to_le_bytes());
    bytes.extend_from_slice(b"hello");
    let result = probe_bytes("comment.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.entry_count, 1);
    assert_eq!(archive.entries[0].name, "a.txt");
    assert!(result.unknown_fields.is_empty());

    // Trailing data after the EOCD record (comment_len left at 0).
    let mut bytes = make_zip(&[ZipEntryFixture {
        name: "b.txt",
        data: b"yo",
        encrypted: false,
    }]);
    bytes.extend_from_slice(b"TRAILING-JUNK");
    let result = probe_bytes("trailing.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.entry_count, 1);
    assert_eq!(archive.entries[0].name, "b.txt");
    assert!(result.unknown_fields.is_empty());
}

#[test]
fn probe_zip_truncates_entry_list_and_marks_unknowns() {
    let names: Vec<String> = (0..55)
        .map(|index| format!("file_{index:02}.txt"))
        .collect();
    let entries: Vec<ZipEntryFixture<'_>> = names
        .iter()
        .map(|name| ZipEntryFixture {
            name,
            data: b"x",
            encrypted: false,
        })
        .collect();
    let bytes = make_zip(&entries);
    let result = probe_bytes("many.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.entry_count, 55);
    assert_eq!(archive.entries.len(), MAX_ZIP_ENTRIES);
    assert_eq!(archive.entries[0].name, "file_00.txt");
    assert_eq!(archive.entries[MAX_ZIP_ENTRIES - 1].name, "file_49.txt");
    assert!(archive.truncated);
    assert_eq!(archive.encrypted, None, "unseen entries could be encrypted");
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "encrypted"));
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("超过上限") && note.contains("50")));
}

#[test]
fn probe_zip_empty_archive_is_valid_empty() {
    let bytes = |entries: &[ZipEntryFixture<'_>]| make_zip(entries);
    let empty = bytes(&[]);
    let result = probe_bytes("empty.zip", &empty);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.entry_count, 0);
    assert!(archive.entries.is_empty());
    assert_eq!(archive.encrypted, Some(false));
    assert!(!archive.truncated);
    assert!(result.unknown_fields.is_empty());
}

#[test]
fn probe_zip_corrupt_archive_reports_unknowns_without_panicking() {
    // Truncated right after the local header magic: no EOCD.
    let result = probe_bytes("broken.zip", b"PK\x03\x04not a real zip");
    let archive = result.archive.expect("archive placeholder");
    assert_eq!(archive.format, "zip");
    assert!(archive.entries.is_empty());
    assert_eq!(archive.encrypted, None);
    for field in ["entry_count", "entries", "encrypted"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}: {:?}",
            result.unknown_fields
        );
    }
    assert!(result.notes.iter().any(|note| note.contains("EOCD")));

    // EOCD present but the central directory signature is corrupted.
    let mut bytes = make_zip(&[ZipEntryFixture {
        name: "a.txt",
        data: b"hi",
        encrypted: false,
    }]);
    let cd_pos = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory present");
    bytes[cd_pos] = b'X';
    let result = probe_bytes("cd-broken.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert!(archive.entries.is_empty());
    assert_eq!(archive.encrypted, None);
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "encrypted"));
    assert!(result.notes.iter().any(|note| note.contains("中央目录")));

    // Malformed ZIP64 markers (no locator/record): unknown count and CD, no panic.
    let mut z64 = b"PK\x05\x06".to_vec();
    push_u16_le(&mut z64, 0);
    push_u16_le(&mut z64, 0);
    push_u16_le(&mut z64, 0xffff);
    push_u16_le(&mut z64, 0xffff);
    push_u32_le(&mut z64, 0xffff_ffff);
    push_u32_le(&mut z64, 0xffff_ffff);
    push_u16_le(&mut z64, 0);
    let result = probe_bytes("bad-zip64.zip", &z64);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "zip");
    assert!(archive.entries.is_empty());
    assert_eq!(archive.encrypted, None);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "entry_count"));
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));
    assert!(result.notes.iter().any(|note| note.contains("ZIP64")));
}

#[test]
fn probe_zip64_single_entry_is_supported() {
    let bytes = make_zip64_single("hello.txt", b"hello zip64");
    let result = probe_bytes("z64.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "zip");
    assert_eq!(archive.entry_count, 1);
    assert_eq!(archive.entries.len(), 1);
    assert_eq!(archive.entries[0].name, "hello.txt");
    assert_eq!(archive.entries[0].compressed_size, Some(11));
    assert_eq!(archive.entries[0].uncompressed_size, Some(11));
    assert_eq!(archive.entries[0].encrypted, Some(false));
    assert!(!archive.truncated);
    assert_eq!(archive.encrypted, Some(false));
    assert!(
        result.unknown_fields.is_empty(),
        "unexpected unknown fields: {:?}",
        result.unknown_fields
    );
    assert!(result.notes.iter().any(|note| note.contains("ZIP64")));
}

#[test]
fn probe_zip64_missing_size_extra_is_reported_as_unknown() {
    let mut bytes = make_zip64_single("hello.txt", b"hello zip64");
    let cd_pos = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory present");
    // Mark both sizes as ZIP64 placeholders without adding the 0x0001 extra field.
    bytes[cd_pos + 20..cd_pos + 24].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
    bytes[cd_pos + 24..cd_pos + 28].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
    let result = probe_bytes("z64-missing-extra.zip", &bytes);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.entries.len(), 1);
    assert_eq!(archive.entries[0].compressed_size, None);
    assert_eq!(archive.entries[0].uncompressed_size, None);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "entry_sizes"));
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("ZIP64 扩展大小")));
}

#[test]
fn probe_other_archive_formats_record_format_without_extracting() {
    let gz = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x00".to_vec();
    let result = probe_bytes("archive.gz", &gz);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "gzip");
    assert_eq!(archive.entry_count, 0);
    assert!(archive.entries.is_empty());
    assert!(!archive.truncated);
    assert_eq!(archive.encrypted, Some(false));
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "entry_count"));

    let result = probe_bytes("archive.tgz", &gz);
    assert_eq!(result.archive.expect("archive").format, "gzip");
    assert!(result.notes.iter().any(|note| note.contains("tgz")));

    let result = probe_bytes("archive.7z", &[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c, 0, 4]);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "7z");
    assert_eq!(archive.encrypted, None);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "encrypted"));
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));

    let result = probe_bytes("archive.rar", b"Rar!\x1a\x07\x00\x00");
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "rar");
    assert_eq!(archive.encrypted, None);

    let mut tar = vec![0u8; 512];
    tar[257..262].copy_from_slice(b"ustar");
    let result = probe_bytes("archive.tar", &tar);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "tar");
    assert_eq!(archive.encrypted, Some(false));
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));

    let result = probe_bytes("archive.deb", b"!<arch>\ndebian-binary");
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "deb");
    assert_eq!(archive.encrypted, Some(false));
    assert!(result.unknown_fields.iter().any(|field| field == "entries"));

    // Extension says tar but header is gzip: report mismatch, trust extension.
    let result = probe_bytes("mismatch.tar", &gz);
    assert_eq!(result.archive.expect("archive").format, "tar");
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("gzip") && note.contains("核对")));
}

#[test]
fn probe_apk_and_jar_use_zip_container_parsing() {
    let apk = make_zip(&[
        ZipEntryFixture {
            name: "AndroidManifest.xml",
            data: b"manifest",
            encrypted: false,
        },
        ZipEntryFixture {
            name: "classes.dex",
            data: b"dex",
            encrypted: false,
        },
    ]);
    let file = classified("app.apk", &apk);
    assert_eq!(file.kind, MaterialKind::Archive);
    assert_eq!(file.mime, "application/vnd.android.package-archive");
    let result = probe_bytes("app.apk", &apk);
    let archive = result.archive.as_ref().expect("archive");
    assert_eq!(archive.format, "apk");
    assert_eq!(archive.entry_count, 2);
    assert_eq!(archive.entries.len(), 2);
    assert_eq!(archive.entries[0].name, "AndroidManifest.xml");
    assert_eq!(archive.entries[1].name, "classes.dex");
    assert!(result.notes.iter().any(|note| note.contains("APK")));
    // The entry payloads are never echoed.
    assert!(!serde_json::to_string(&result)
        .expect("serialize")
        .contains("manifest"));

    let jar = make_zip(&[ZipEntryFixture {
        name: "META-INF/MANIFEST.MF",
        data: b"Manifest-Version: 1.0",
        encrypted: false,
    }]);
    let result = probe_bytes("tool.jar", &jar);
    let archive = result.archive.expect("archive");
    assert_eq!(archive.format, "jar");
    assert_eq!(archive.entries[0].name, "META-INF/MANIFEST.MF");
}

// ---------------------------------------------------------------------------
// PDF / image probing
// ---------------------------------------------------------------------------

fn make_pdf_bytes(encrypted: bool) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
    if encrypted {
        out.extend_from_slice(b"trailer\n<< /Root 1 0 R /Encrypt 2 0 R >>\n");
    } else {
        out.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n");
    }
    out.extend_from_slice(b"%%EOF\n");
    out
}

#[test]
fn probe_pdf_reports_version_encrypt_heuristic_and_unknown_page_count() {
    let result = probe_bytes("doc.pdf", &make_pdf_bytes(false));
    let pdf = result.pdf.expect("pdf");
    assert_eq!(pdf.header, "PDF-1.4");
    assert_eq!(pdf.encrypted, Some(false));
    assert_eq!(pdf.page_count, None);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "page_count"));
    assert!(result.notes.iter().any(|note| note.contains("/Encrypt")));
    assert!(result.notes.iter().any(|note| note.contains("页数")));

    let result = probe_bytes("locked.pdf", &make_pdf_bytes(true));
    let pdf = result.pdf.expect("pdf");
    assert_eq!(pdf.header, "PDF-1.4");
    assert_eq!(pdf.encrypted, Some(true));
    assert_eq!(pdf.page_count, None);
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "page_count"));

    // A .pdf without a valid header: do not invent a version or encryption state.
    let result = probe_bytes("corrupt.pdf", b"this is not a pdf");
    let pdf = result.pdf.expect("pdf placeholder");
    assert_eq!(pdf.header, "unknown");
    assert_eq!(pdf.encrypted, None);
    assert_eq!(pdf.page_count, None);
    for field in ["header", "encrypted", "page_count"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}"
        );
    }

    // Valid magic sniffed without a .pdf extension.
    let file = classified("blob.dat", &make_pdf_bytes(false));
    assert_eq!(file.kind, MaterialKind::Pdf);
    assert_eq!(file.mime, "application/pdf");
}

#[test]
fn probe_images_extract_dimensions() {
    let png = make_png(800, 600);
    let result = probe_bytes("flag.png", &png);
    let image = result.image.expect("image");
    assert_eq!(image.format, "png");
    assert_eq!(image.width, Some(800));
    assert_eq!(image.height, Some(600));
    assert!(result.unknown_fields.is_empty());

    let result = probe_bytes("photo.jpg", &make_jpeg(640, 480));
    let image = result.image.expect("image");
    assert_eq!(image.format, "jpeg");
    assert_eq!((image.width, image.height), (Some(640), Some(480)));
    assert!(result.unknown_fields.is_empty());

    let result = probe_bytes("anim.gif", &make_gif(320, 200));
    let image = result.image.expect("image");
    assert_eq!(image.format, "gif");
    assert_eq!((image.width, image.height), (Some(320), Some(200)));

    let result = probe_bytes("bitmap.bmp", &make_bmp(128, 64));
    let image = result.image.expect("image");
    assert_eq!(image.format, "bmp");
    assert_eq!((image.width, image.height), (Some(128), Some(64)));

    // Top-down BMP: negative height is reported as its absolute value.
    let result = probe_bytes("topdown.bmp", &make_bmp(128, -64));
    let image = result.image.expect("image");
    assert_eq!((image.width, image.height), (Some(128), Some(64)));

    let result = probe_bytes("pic.webp", &make_webp_vp8x(300, 200));
    let image = result.image.expect("image");
    assert_eq!(image.format, "webp");
    assert_eq!((image.width, image.height), (Some(300), Some(200)));

    let result = probe_bytes("lossless.webp", &make_webp_vp8l(123, 45));
    let image = result.image.expect("image");
    assert_eq!((image.width, image.height), (Some(123), Some(45)));

    let result = probe_bytes("icon.ico", &make_ico(32, 16));
    let image = result.image.expect("image");
    assert_eq!(image.format, "ico");
    assert_eq!((image.width, image.height), (Some(32), Some(16)));

    let result = probe_bytes("scan.tiff", &make_tiff(640, 480));
    let image = result.image.expect("image");
    assert_eq!(image.format, "tiff");
    assert_eq!((image.width, image.height), (Some(640), Some(480)));

    // SVG is text-based; dimensions are not guessed.
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"></svg>"#;
    let result = probe_bytes("vector.svg", svg);
    let image = result.image.expect("image");
    assert_eq!(image.format, "svg");
    assert_eq!((image.width, image.height), (None, None));
    assert!(result.unknown_fields.iter().any(|field| field == "width"));
    assert!(result.unknown_fields.iter().any(|field| field == "height"));

    // Truncated PNG header: format known, dimensions unknown.
    let truncated = &png[..18];
    let result = probe_bytes("truncated.png", truncated);
    let image = result.image.expect("image");
    assert_eq!(image.format, "png");
    assert_eq!((image.width, image.height), (None, None));
    assert!(result.unknown_fields.iter().any(|field| field == "width"));

    // Garbage under a .png extension: neither format nor dimensions are invented.
    let result = probe_bytes("fake.png", b"plain text, not a png");
    let image = result.image.expect("image");
    assert_eq!(image.format, "unknown");
    assert_eq!((image.width, image.height), (None, None));
    for field in ["format", "width", "height"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}"
        );
    }
}

// ---------------------------------------------------------------------------
// Binary / document / other probing
// ---------------------------------------------------------------------------

#[test]
fn probe_binary_reports_magic_and_unknowns_without_echoing_payload() {
    let secret = b"SECRET_BINARY_PAYLOAD_DO_NOT_ECHO";
    let mut bytes = make_pe();
    bytes.extend_from_slice(secret);
    let result = probe_bytes("tool.exe", &bytes);
    assert_eq!(result.kind, MaterialKind::Binary);
    assert!(result.elf.is_none() && result.archive.is_none() && result.image.is_none());
    assert!(result.notes.iter().any(|note| note.contains("PE")));
    for field in ["architecture", "imports", "packer", "sections"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}"
        );
    }
    assert!(!serde_json::to_string(&result)
        .expect("serialize")
        .contains("SECRET_BINARY_PAYLOAD"));
    assert!(result
        .notes
        .iter()
        .all(|note| !note.contains("SECRET_BINARY_PAYLOAD")));

    // WASM magic.
    let result = probe_bytes("module.wasm", &[0x00, b'a', b's', b'm', 1, 0, 0, 0, 0, 0]);
    assert!(result.notes.iter().any(|note| note.contains("WebAssembly")));
    for field in ["imports", "exports", "sections"] {
        assert!(result.unknown_fields.iter().any(|item| item == field));
    }

    // Generic binary without a recognized header.
    let result = probe_bytes("data.bin", b"\xde\xad\xbe\xef\x00\x01\x02");
    assert_eq!(result.kind, MaterialKind::Binary);
    for field in ["architecture", "packer", "strings"] {
        assert!(result.unknown_fields.iter().any(|item| item == field));
    }
    assert!(result.notes.iter().any(|note| note.contains("未执行")));

    // Known binary extension without matching magic still reports unknowns.
    let result = probe_bytes("maybe.exe", b"not a pe");
    assert!(result.notes.iter().any(|note| note.contains("PE")));
    assert!(result.unknown_fields.iter().any(|field| field == "imports"));
}

#[test]
fn probe_document_and_other_materials_report_structure_without_parsing_content() {
    // docx is a ZIP/OOXML document by extension, not an Archive kind.
    let docx = make_zip(&[ZipEntryFixture {
        name: "word/document.xml",
        data: b"<w:document/>",
        encrypted: false,
    }]);
    let file = classified("report.docx", &docx);
    assert_eq!(file.kind, MaterialKind::Document);
    let result = probe_bytes("report.docx", &docx);
    assert!(
        result.archive.is_none(),
        "docx probing must not list archive entries"
    );
    assert!(result.notes.iter().any(|note| note.contains("ZIP/OOXML")));
    for field in ["content", "page_count", "macros", "encrypted"] {
        assert!(
            result.unknown_fields.iter().any(|item| item == field),
            "missing unknown field {field}"
        );
    }
    assert!(!serde_json::to_string(&result)
        .expect("serialize")
        .contains("w:document"));

    // OLE compound document.
    let mut ole = vec![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
    ole.extend_from_slice(&[0u8; 64]);
    let result = probe_bytes("old.doc", &ole);
    assert!(result.notes.iter().any(|note| note.contains("OLE")));

    // PCAP traffic capture.
    let pcap = make_pcap();
    let file = classified("capture.pcap", &pcap);
    assert_eq!(file.kind, MaterialKind::Other);
    assert_eq!(file.mime, "application/vnd.tcpdump.pcap");
    let result = probe_bytes("capture.pcap", &pcap);
    assert!(result.notes.iter().any(|note| note.contains("流量")));
    for field in ["packet_count", "protocols"] {
        assert!(result.unknown_fields.iter().any(|item| item == field));
    }
    assert!(result.elf.is_none() && result.text.is_none());

    // PCAP magic without an extension hint still informs the notes.
    let result = probe_bytes("unknown.pcapng", &make_pcapng());
    assert!(result.notes.iter().any(|note| note.contains("pcapng")));

    // SQLite database.
    let mut sqlite = b"SQLite format 3\0".to_vec();
    sqlite.extend_from_slice(&[0u8; 32]);
    let result = probe_bytes("app.db", &sqlite);
    assert!(result.notes.iter().any(|note| note.contains("SQLite")));
    assert!(result.unknown_fields.iter().any(|field| field == "schema"));
    assert!(result.unknown_fields.iter().any(|field| field == "rows"));

    // Memory dump.
    let result = probe_bytes("dump.mem", &[0u8; 64]);
    assert!(result.notes.iter().any(|note| note.contains("内存")));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "processes"));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "memory_regions"));

    // Disk image.
    let result = probe_bytes("disk.img", &[0u8; 64]);
    assert!(result.notes.iter().any(|note| note.contains("磁盘")));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "partitions"));

    // Python bytecode.
    let result = probe_bytes("module.pyc", &[0x55, 0x0d, 0x0d, 0x0a, 0, 0, 0, 0]);
    assert!(result.notes.iter().any(|note| note.contains("Python")));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "python_version"));

    // Generic "other" material.
    let result = probe_bytes("mystery.db", b"just some bytes");
    assert!(result
        .notes
        .iter()
        .any(|note| note.contains("其他类型材料")));
    assert!(result
        .unknown_fields
        .iter()
        .any(|field| field == "format_details"));
}

// ---------------------------------------------------------------------------
// Robustness and metadata invariants
// ---------------------------------------------------------------------------

#[test]
fn probe_malformed_inputs_never_panic_and_never_fabricate_text_stats() {
    let seeds: Vec<(&str, Vec<u8>)> = vec![
        ("elf", elf_header(2, 1, 2, 62, 0x401000)),
        (
            "zip",
            make_zip(&[ZipEntryFixture {
                name: "a.txt",
                data: b"hello",
                encrypted: true,
            }]),
        ),
        ("zip64", make_zip64_single("a.txt", b"hello")),
        ("png", make_png(64, 32)),
        ("jpeg", make_jpeg(64, 32)),
        ("gif", make_gif(64, 32)),
        ("bmp", make_bmp(64, 32)),
        ("webp", make_webp_vp8x(64, 32)),
        ("tiff", make_tiff(64, 32)),
        ("ico", make_ico(32, 32)),
        ("pdf", make_pdf_bytes(true)),
        ("pe", make_pe()),
        ("pcap", make_pcap()),
        ("pcapng", make_pcapng()),
        ("sqlite", b"SQLite format 3\0with some more bytes".to_vec()),
        ("wasm", vec![0x00, b'a', b's', b'm', 1, 0, 0, 0, 0, 0, 0, 0]),
        ("dex", b"dex\n035\0some bytes".to_vec()),
    ];
    let kinds = [
        MaterialKind::Text,
        MaterialKind::Elf,
        MaterialKind::Archive,
        MaterialKind::Pdf,
        MaterialKind::Image,
        MaterialKind::Binary,
        MaterialKind::Document,
        MaterialKind::Other,
    ];
    for (label, bytes) in &seeds {
        // Every prefix of every fixture, under every kind.
        for end in 0..=bytes.len() {
            for kind in kinds {
                let result = probe_material(&ProbeInput {
                    material_id: "mat_fuzz",
                    filename: "fuzz.bin",
                    kind,
                    mime: "application/octet-stream",
                    bytes: &bytes[..end],
                    target: None,
                    provided_info: Vec::new(),
                });
                // Unknown fields / notes must remain deduplicated and no raw
                // marker can sneak into notes.
                let mut seen = std::collections::BTreeSet::new();
                for field in &result.unknown_fields {
                    assert!(
                        seen.insert(field.clone()),
                        "{label}: duplicate unknown field {field}"
                    );
                }
                assert_eq!(
                    result.size, end as u64,
                    "{label}: size must be actual bytes"
                );
                assert_eq!(result.kind, kind);
            }
        }
        // Classification must never panic on any prefix either.
        for end in 1..=bytes.len() {
            let _ = classify_file("fuzz.bin", &bytes[..end], MAX);
            let _ = classify_file("fuzz.xyz", &bytes[..end], MAX);
            let _ = classify_file("fuzz.txt", &bytes[..end], MAX);
        }
    }

    // Deterministic pseudo-random garbage.
    let mut state = 0x1234_5678_9abc_def0u64;
    for len in [
        0usize, 1, 2, 3, 4, 7, 8, 15, 16, 17, 22, 31, 46, 64, 100, 257, 300,
    ] {
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            bytes.push((state >> 33) as u8);
        }
        for kind in kinds {
            let _ = probe_material(&ProbeInput {
                material_id: "mat_fuzz",
                filename: "random.bin",
                kind,
                mime: "",
                bytes: &bytes,
                target: None,
                provided_info: Vec::new(),
            });
        }
        let _ = classify_file("random.xyz", &bytes, MAX);
    }

    // Arbitrary bytes under a text extension must never panic or claim text
    // stats for undecodable data.
    // 0xD800 is an unpaired high surrogate, so the UTF-16 BOM content is invalid.
    let binary_like = [0xff, 0xfe, 0x00, 0x01, 0x80, 0x7f, 0x00, 0xd8];
    let result = probe_bytes("weird.txt", &binary_like);
    assert!(result.encoding.is_none());
    assert!(result.text.is_none());
}

#[test]
fn probe_unknown_fields_and_notes_are_deterministic_and_deduplicated() {
    let bytes = elf_header(2, 1, 2, 62, 0x401000);
    let first = probe_bytes("chall.elf", &bytes);
    let second = probe_bytes("chall.elf", &bytes);
    assert_eq!(first.unknown_fields, second.unknown_fields);
    assert_eq!(first.notes, second.notes);
    assert_eq!(first.sha256, second.sha256);
    assert!(first.sha256.len() == 64 && first.sha256.chars().all(|c| c.is_ascii_hexdigit()));

    let mut deduped = first.unknown_fields.clone();
    deduped.sort();
    deduped.dedup();
    let mut original = first.unknown_fields.clone();
    original.sort();
    assert_eq!(
        deduped, original,
        "unknown fields must not contain duplicates"
    );

    // Direct probe with an invalid filename still produces a normalized-ish
    // result with a note instead of panicking.
    let result = probe_material(&ProbeInput {
        material_id: "mat_direct",
        filename: "../..",
        kind: MaterialKind::Text,
        mime: "text/plain",
        bytes: b"hello",
        target: None,
        provided_info: Vec::new(),
    });
    assert_eq!(result.material_version_id, "mat_direct");
    assert!(result.notes.iter().any(|note| note.contains("规范化")));
    assert_eq!(result.sha256, util::sha256_hex(b"hello"));
}

#[test]
fn classify_returns_original_bytes_sha_and_normalized_basename() {
    let bytes = b"original bytes\n";
    let file = classify_file("nested/dir/../notes.txt", bytes, MAX).expect("accepted");
    assert_eq!(file.filename, "notes.txt");
    assert_eq!(file.bytes, bytes);
    assert_eq!(file.sha256, util::sha256_hex(bytes));

    // Extensions are parsed from the basename; hidden dotfiles have none.
    let file = classify_file(".hidden", b"hello", MAX).expect_err("unknown hidden text");
    assert_eq!(file.code, "unknown_format");
    let result = probe_bytes("dir/file.tar.gz", &[0x1f, 0x8b, 0x08, 0x00]);
    assert_eq!(result.extension.as_deref(), Some("gz"));
    assert_eq!(result.archive.expect("archive").format, "gzip");
}

// ---------------------------------------------------------------------------
// Large uploads and virtual-machine materials
// ---------------------------------------------------------------------------

#[test]
fn classify_treats_zero_max_bytes_as_unlimited_and_keeps_positive_limits() {
    let file = classify_file("big.txt", b"0123456789ABCDEF", 0).expect("0 means unlimited");
    assert_eq!(file.kind, MaterialKind::Text);
    assert_eq!(file.bytes.len(), 16);

    let meta = classify_metadata("big.txt", b"0123456789", 5_000_000_000, 0)
        .expect("0 means unlimited for large metadata");
    assert_eq!(meta.kind, MaterialKind::Text);

    let error = classify_metadata("big.txt", b"0123456789", 100, 10)
        .expect_err("positive limit must still reject");
    assert_eq!(error.code, "file_too_large");
    assert!(error.message.contains("100"));
    assert!(error.message.contains("10"));

    let error = classify_file("big.txt", b"0123456789A", 10).expect_err("per-file limit");
    assert_eq!(error.code, "file_too_large");
}

#[test]
fn classify_accepts_virtual_machine_extensions_with_reasonable_metadata() {
    let cases: &[(&str, MaterialKind, &str)] = &[
        ("disk.vmdk", MaterialKind::Other, "application/x-vmdk"),
        ("disk.vdi", MaterialKind::Other, "application/x-vdi"),
        ("disk.vhd", MaterialKind::Other, "application/x-vhd"),
        ("disk.vhdx", MaterialKind::Other, "application/x-vhdx"),
        ("disk.qcow", MaterialKind::Other, "application/x-qcow"),
        ("disk.qcow2", MaterialKind::Other, "application/x-qcow2"),
        (
            "appliance.ova",
            MaterialKind::Archive,
            "application/x-virtualbox-ova",
        ),
        ("appliance.ovf", MaterialKind::Text, "application/xml"),
        ("machine.vbox", MaterialKind::Text, "application/xml"),
        ("machine.vmsd", MaterialKind::Text, "text/plain"),
        (
            "state.vmsn",
            MaterialKind::Other,
            "application/octet-stream",
        ),
    ];
    let supported = supported_extensions();
    for (name, kind, mime) in cases {
        let extension = name.rsplit('.').next().unwrap();
        assert!(
            supported.iter().any(|item| item == extension),
            "VM extension .{extension} must be advertised"
        );
        let file = classify_file(name, b"some sample bytes", MAX)
            .unwrap_or_else(|error| panic!("{name} rejected: {error:?}"));
        assert_eq!(file.kind, *kind, "kind mismatch for {name}");
        assert_eq!(file.mime, *mime, "mime mismatch for {name}");
    }

    // XML-ish VM descriptors are Text even when they contain markup.
    let ovf = classified("machine.ovf", b"<?xml version=\"1.0\"?><ovf/>");
    assert_eq!(ovf.kind, MaterialKind::Text);
    let ovf_probe = probe_bytes("machine.ovf", b"<?xml version=\"1.0\"?><ovf/>");
    assert_eq!(ovf_probe.extension.as_deref(), Some("ovf"));
    assert!(ovf_probe.text.is_some());

    // Disk image extensions produce the disk/image note in Probe.
    let vmdk_probe = probe_bytes("disk.vmdk", b"VMDK\x03\x00\x00\x00payload");
    assert!(
        vmdk_probe.notes.iter().any(|n| n.contains("磁盘/镜像")),
        "notes: {:?}",
        vmdk_probe.notes
    );
}

#[test]
fn probe_large_uses_bounded_head_and_marks_skipped_full_parse() {
    let sha = "b".repeat(64);
    let text_head = b"alpha\nbeta\nalpha\n";
    let meta = classify_metadata("huge.txt", text_head, 5_000_000_000, 0)
        .expect("large text classification");
    assert_eq!(meta.kind, MaterialKind::Text);
    assert_eq!(meta.mime, "text/plain");
    let text_probe = probe_material_large(&LargeProbeInput {
        material_id: "mat_large_text",
        filename: &meta.filename,
        kind: meta.kind,
        mime: &meta.mime,
        head: text_head,
        size: 5_000_000_000,
        sha256: &sha,
        target: Some("large target"),
        provided_info: vec!["hint".to_string()],
    });
    assert_eq!(text_probe.size, 5_000_000_000);
    assert_eq!(text_probe.sha256, sha);
    assert_eq!(text_probe.kind, MaterialKind::Text);
    assert_eq!(text_probe.mime, "text/plain");
    assert!(
        text_probe.text.is_none(),
        "must not report whole-file text stats"
    );
    assert!(text_probe.unknown_fields.contains(&"text".to_string()));
    assert!(text_probe.unknown_fields.contains(&"encoding".to_string()));
    assert!(text_probe
        .notes
        .iter()
        .any(|n| n.contains("文件较大") && n.contains("未加载全文解析")));
    assert!(text_probe.interaction.is_some());

    // A UTF-8 prefix truncated in the middle of a multi-byte character still
    // classifies as Text.
    let mut cn_head = "中文文本".as_bytes().to_vec();
    cn_head.push(0xe4);
    let cn_meta = classify_metadata("large.txt", &cn_head, 1_000_000, 0)
        .expect("truncated UTF-8 prefix should classify");
    assert_eq!(cn_meta.kind, MaterialKind::Text);

    // VM disk image (Other) keeps its kind/mime and disk note.
    let vm_head = b"VMDK\x03\x00\x00\x00payload";
    let vm_meta = classify_metadata("disk.vmdk", vm_head, 2_000_000_000, 0)
        .expect("large vmdk classification");
    assert_eq!(vm_meta.kind, MaterialKind::Other);
    assert_eq!(vm_meta.mime, "application/x-vmdk");
    let vm_probe = probe_material_large(&LargeProbeInput {
        material_id: "mat_large_vm",
        filename: &vm_meta.filename,
        kind: vm_meta.kind,
        mime: &vm_meta.mime,
        head: vm_head,
        size: 2_000_000_000,
        sha256: &sha,
        target: None,
        provided_info: Vec::new(),
    });
    assert_eq!(vm_probe.size, 2_000_000_000);
    assert!(vm_probe.notes.iter().any(|n| n.contains("磁盘/镜像")));
    assert!(vm_probe.notes.iter().any(|n| n.contains("文件较大")));

    // Large ZIP: record format only, no central-directory parse over a partial head.
    let zip = make_zip(&[ZipEntryFixture {
        name: "a.txt",
        data: b"hi",
        encrypted: false,
    }]);
    let zip_meta =
        classify_metadata("huge.zip", &zip, 3_000_000_000, 0).expect("large zip classification");
    assert_eq!(zip_meta.kind, MaterialKind::Archive);
    let zip_probe = probe_material_large(&LargeProbeInput {
        material_id: "mat_large_zip",
        filename: &zip_meta.filename,
        kind: zip_meta.kind,
        mime: &zip_meta.mime,
        head: &zip,
        size: 3_000_000_000,
        sha256: &sha,
        target: None,
        provided_info: Vec::new(),
    });
    assert_eq!(zip_probe.kind, MaterialKind::Archive);
    let archive = zip_probe.archive.expect("archive probe present");
    assert_eq!(archive.format, "zip");
    assert!(archive.entries.is_empty());
    assert!(zip_probe
        .unknown_fields
        .contains(&"entry_count".to_string()));
    assert!(zip_probe
        .notes
        .iter()
        .any(|n| n.contains("文件较大") && n.contains("未加载全文解析")));

    // Large ELF header prefix parses the header without touching the whole file.
    let elf_head = elf_header(2, 1, 2, 62, 0x401000);
    let elf_meta = classify_metadata("huge.elf", &elf_head, 1_000_000_000, 0)
        .expect("large elf classification");
    assert_eq!(elf_meta.kind, MaterialKind::Elf);
    let elf_probe = probe_material_large(&LargeProbeInput {
        material_id: "mat_large_elf",
        filename: &elf_meta.filename,
        kind: elf_meta.kind,
        mime: &elf_meta.mime,
        head: &elf_head,
        size: 1_000_000_000,
        sha256: &sha,
        target: None,
        provided_info: Vec::new(),
    });
    assert_eq!(elf_probe.kind, MaterialKind::Elf);
    assert!(elf_probe.elf.is_some());
    assert!(elf_probe.notes.iter().any(|n| n.contains("文件较大")));
}
