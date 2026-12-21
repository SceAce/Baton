#!/usr/bin/env python3
"""Build synthetic fingerprint -> KB retrieval datasets for fingerprint training.

Reads ``data/knowledge/ctf_kb.jsonl`` (and optional ``eval_queries.jsonl``), then
generates diverse fingerprint queries resembling real Baton probe inputs:
filenames, kinds, magic bytes, probe metadata, keywords, paraphrased
descriptions, typos, mixed Chinese/English and short/weak clues.

Splits are by KB entry (train / dev / test) so held-out entries are never seen
during training. Hard negatives are drawn only from train entries. OOD and
ambiguous no-match queries are added to dev/test for threshold calibration.

Outputs (default under data/knowledge/):
  fp_train.jsonl          train pairs with hard_negative_ids
  fp_dev.jsonl            dev positives + no-match negatives
  fp_test.jsonl           test positives + no-match negatives
  fp_eval_external.jsonl  normalized eval_queries.jsonl (if present; no leakage)
  fp_dataset_meta.json    counts, splits, seed, KB hash, leakage checks
"""
from __future__ import annotations

import argparse
import json
import random
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    DEFAULT_EVAL_QUERIES_PATH,
    build_kb_text,
    load_kb_entries,
    normalize_whitespace,
    read_jsonl,
    resolve_data_dir,
    resolve_kb_path,
    sha256_file,
    sha256_text,
    truncate_text,
    utc_now_iso,
    write_json,
    write_jsonl,
)

GENERATOR_VERSION = "2026-12-v1"

# ---------------------------------------------------------------------------
# Artifact / file-type profiles
# ---------------------------------------------------------------------------
# Each profile describes a realistic material fingerprint type. Patterns match
# against the KB entry's title/summary/keywords/excerpt/category/commands.

PROFILES: List[Dict[str, Any]] = [
    {
        "id": "pcap",
        "patterns": [r"\bpcapng?\b", r"流量", r"wireshark", r"tshark", r"tcpdump", r"数据包", r"packet capture"],
        "files": ["capture.pcap", "traffic.pcapng", "dump.pcap", "net.pcap", "challenge.pcapng"],
        "kind": "binary",
        "ext": "pcap",
        "mime": "application/vnd.tcpdump.pcap",
        "magic": ["d4 c3 b2 a1 02 00 04 00", "0a 0d 0d 0a 1b 00 00 00", "4d 3c b2 a1"],
        "probe": [
            "pcap: linktype=1 snaplen=65535 packets=142",
            "pcap: linktype=1 snaplen=262144 packets=38",
        ],
        "tools": ["wireshark", "tshark", "tcpdump", "NetworkMiner"],
        "hints_zh": ["流量分析", "抓包文件", "网络流量"],
        "hints_en": ["packet capture", "network traffic", "pcap analysis"],
    },
    {
        "id": "zip",
        "patterns": [r"\bzip\b", r"压缩包", r"归档", r"\barchive\b", r"伪加密", r"\bcrc32?\b"],
        "files": ["challenge.zip", "archive.zip", "attachment.zip", "backup.zip", "secret.zip"],
        "kind": "archive",
        "ext": "zip",
        "mime": "application/zip",
        "magic": ["50 4b 03 04 14 00 00 00", "50 4b 03 04 0a 00 00 00"],
        "probe": [
            "archive: format=zip entry_count=4 truncated=false encrypted=unknown entries=[flag.txt, readme.txt, secret.png, notes.md]",
            "archive: format=zip entry_count=2 truncated=false encrypted=true entries=[flag.txt, data.bin]",
            "archive: format=zip entry_count=7 truncated=false encrypted=unknown entries=[src/, main.py, flag.txt]",
        ],
        "tools": ["unzip", "7z", "zipinfo", "binwalk", "010 Editor"],
        "hints_zh": ["压缩包", "归档文件", "伪加密"],
        "hints_en": ["zip archive", "compressed archive", "archive file"],
    },
    {
        "id": "rar",
        "patterns": [r"\brar\b", r"压缩包", r"归档", r"\barchive\b"],
        "files": ["challenge.rar", "archive.rar", "attachment.rar"],
        "kind": "archive",
        "ext": "rar",
        "mime": "application/x-rar-compressed",
        "magic": ["52 61 72 21 1a 07 00", "52 61 72 21 1a 07 01 00"],
        "probe": ["archive: format=rar entry_count=3 truncated=false encrypted=unknown entries=[flag.txt, readme.txt, hint.txt]"],
        "tools": ["unrar", "7z", "binwalk"],
        "hints_zh": ["压缩包", "归档文件"],
        "hints_en": ["rar archive", "compressed archive"],
    },
    {
        "id": "sevenz",
        "patterns": [r"\b7z\b", r"7-zip", r"7zip", r"压缩包", r"归档", r"\barchive\b"],
        "files": ["challenge.7z", "archive.7z", "data.7z"],
        "kind": "archive",
        "ext": "7z",
        "mime": "application/x-7z-compressed",
        "magic": ["37 7a bc af 27 1c 00 04"],
        "probe": ["archive: format=7z entry_count=5 truncated=false encrypted=unknown entries=[flag.txt, readme.txt]"],
        "tools": ["7z", "binwalk"],
        "hints_zh": ["压缩包", "归档文件"],
        "hints_en": ["7z archive", "compressed archive"],
    },
    {
        "id": "gzip",
        "patterns": [r"\bgzip\b", r"\.gz\b", r"tar\.gz", r"压缩包", r"\barchive\b"],
        "files": ["data.tar.gz", "backup.gz", "logs.tar.gz"],
        "kind": "archive",
        "ext": "gz",
        "mime": "application/gzip",
        "magic": ["1f 8b 08 00 00 00 00 00"],
        "probe": ["archive: format=gzip entry_count=12 truncated=false encrypted=unknown entries=[logs/, access.log, flag.txt]"],
        "tools": ["gzip", "tar", "binwalk"],
        "hints_zh": ["压缩包", "gzip 压缩"],
        "hints_en": ["gzip archive", "compressed file"],
    },
    {
        "id": "png",
        "patterns": [r"\bpng\b", r"图片", r"stego", r"\blsb\b", r"\bexif\b"],
        "files": ["secret.png", "challenge.png", "image.png", "hidden.png", "cover.png"],
        "kind": "image",
        "ext": "png",
        "mime": "image/png",
        "magic": ["89 50 4e 47 0d 0a 1a 0a", "89 50 4e 47 0d 0a 1a 0a 00 00 00 0d"],
        "probe": [
            "image: format=png width=800 height=600",
            "image: format=png width=1920 height=1080",
        ],
        "tools": ["zsteg", "stegsolve", "exiftool", "binwalk", "steghide", "010 Editor"],
        "hints_zh": ["图片隐写", "图像文件", "PNG 图片"],
        "hints_en": ["png image", "image steganography", "picture file"],
    },
    {
        "id": "jpg",
        "patterns": [r"\bjpe?g\b", r"图片", r"stego", r"\bexif\b"],
        "files": ["photo.jpg", "secret.jpeg", "image.jpg", "holiday.jpg"],
        "kind": "image",
        "ext": "jpg",
        "mime": "image/jpeg",
        "magic": ["ff d8 ff e0 00 10 4a 46 49 46", "ff d8 ff e1 00 18 45 78 69 66"],
        "probe": ["image: format=jpeg width=1024 height=768"],
        "tools": ["exiftool", "steghide", "stegsolve", "binwalk", "jsteg"],
        "hints_zh": ["图片隐写", "JPEG 图片"],
        "hints_en": ["jpeg image", "image steganography", "photo file"],
    },
    {
        "id": "gif",
        "patterns": [r"\bgif\b", r"图片", r"stego"],
        "files": ["anim.gif", "hidden.gif", "image.gif"],
        "kind": "image",
        "ext": "gif",
        "mime": "image/gif",
        "magic": ["47 49 46 38 39 61", "47 49 46 38 37 61"],
        "probe": ["image: format=gif width=320 height=240"],
        "tools": ["stegsolve", "binwalk", "exiftool"],
        "hints_zh": ["GIF 图片", "图片隐写"],
        "hints_en": ["gif image", "steganography"],
    },
    {
        "id": "bmp",
        "patterns": [r"\bbmp\b", r"图片", r"stego"],
        "files": ["image.bmp", "cover.bmp", "secret.bmp"],
        "kind": "image",
        "ext": "bmp",
        "mime": "image/bmp",
        "magic": ["42 4d 36 00 00 00 00 00"],
        "probe": ["image: format=bmp width=64 height=64"],
        "tools": ["stegsolve", "010 Editor", "binwalk"],
        "hints_zh": ["BMP 图片", "位图隐写"],
        "hints_en": ["bmp image", "bitmap"],
    },
    {
        "id": "webp",
        "patterns": [r"\bwebp\b", r"图片", r"stego"],
        "files": ["image.webp", "secret.webp", "cover.webp"],
        "kind": "image",
        "ext": "webp",
        "mime": "image/webp",
        "magic": ["52 49 46 46 24 00 00 00 57 45 42 50"],
        "probe": ["image: format=webp width=512 height=512"],
        "tools": ["exiftool", "binwalk", "webpinfo"],
        "hints_zh": ["WebP 图片", "图片隐写"],
        "hints_en": ["webp image", "image steganography"],
    },
    {
        "id": "pdf",
        "patterns": [r"\bpdf\b", r"qpdf", r"pdfdetach", r"peepdf"],
        "files": ["document.pdf", "challenge.pdf", "report.pdf", "attachment.pdf"],
        "kind": "pdf",
        "ext": "pdf",
        "mime": "application/pdf",
        "magic": ["25 50 44 46 2d 31 2e 37", "25 50 44 46 2d 31 2e 34"],
        "probe": [
            "pdf: header=%PDF-1.7 encrypted=false page_count=12",
            "pdf: header=%PDF-1.4 encrypted=true page_count=3",
            "pdf: header=%PDF-1.5 encrypted=false page_count=1",
        ],
        "tools": ["qpdf", "pdfdetach", "peepdf", "pdfjs", "pdf-parser", "exiftool"],
        "hints_zh": ["PDF 文档", "PDF 隐写", "PDF 文件"],
        "hints_en": ["pdf document", "pdf structure", "pdf steganography"],
    },
    {
        "id": "elf",
        "patterns": [r"\belf(?:32|64)?\b", r"逆向", r"reverse", r"ghidra", r"\bida\b", r"\bbinary\b", r"二进制", r"\bpwn\b", r"rop", r"ret2", r"栈溢出", r"buffer overflow", r"栈漏洞", r"crackme"],
        "files": ["challenge", "crackme", "vuln", "pwn", "attachment", "task_binary"],
        "kind": "binary",
        "ext": "",
        "mime": "application/x-executable",
        "magic": ["7f 45 4c 46 02 01 01 00", "7f 45 4c 46 01 01 01 00"],
        "probe": [
            "elf: class=ELF64 endianness=little type=EXEC machine=x86_64 entry=0x401000 stripped=true",
            "elf: class=ELF64 endianness=little type=DYN machine=x86_64 entry=0x4010a0 stripped=false",
            "elf: class=ELF32 endianness=little type=EXEC machine=Intel 80386 entry=0x8049000 stripped=true",
        ],
        "tools": ["ghidra", "ida", "objdump", "readelf", "strings", "gdb", "pwntools", "radare2"],
        "hints_zh": ["二进制逆向", "可执行文件", "ELF 程序"],
        "hints_en": ["elf binary", "reverse engineering", "executable file"],
    },
    {
        "id": "pe",
        "patterns": [r"\bpe\b", r"\.exe\b", r"\bexe\b", r"\bdll\b", r"windows", r"crackme", r"逆向"],
        "files": ["crackme.exe", "challenge.exe", "setup.exe", "app.dll"],
        "kind": "binary",
        "ext": "exe",
        "mime": "application/vnd.microsoft.portable-executable",
        "magic": ["4d 5a 90 00 03 00 00 00", "4d 5a 50 00 02 00 00 00"],
        "probe": ["pe: machine=x86_64 sections=.text,.rdata,.data import=user32.dll"],
        "tools": ["ida", "ghidra", "x64dbg", "dnSpy", "die", "strings"],
        "hints_zh": ["Windows 可执行文件", "PE 文件", "逆向分析"],
        "hints_en": ["windows executable", "pe binary", "reverse engineering"],
    },
    {
        "id": "apk",
        "patterns": [r"\bapk\b", r"android", r"安卓", r"\bdex\b", r"smali", r"\bfrida\b", r"jadx", r"apktool"],
        "files": ["app.apk", "challenge.apk", "mobile.apk", "target.apk"],
        "kind": "archive",
        "ext": "apk",
        "mime": "application/vnd.android.package-archive",
        "magic": ["50 4b 03 04 14 00 08 00 08 00"],
        "probe": [
            "archive: format=zip entry_count=9 truncated=false encrypted=unknown entries=[AndroidManifest.xml, classes.dex, resources.arsc, lib/arm64-v8a/libnative.so, META-INF/MANIFEST.MF]",
        ],
        "tools": ["jadx", "apktool", "frida", "dex2jar", "jd-gui", "adb"],
        "hints_zh": ["安卓应用", "APK 逆向", "移动端题目"],
        "hints_en": ["android apk", "mobile application", "apk reverse"],
    },
    {
        "id": "pyc",
        "patterns": [r"\bpyc\b", r"pycdc", r"uncompyle", r"decompyle", r"pyinstxtractor", r"字节码", r"bytecode", r"pyinstaller"],
        "files": ["secret.pyc", "main.pyc", "challenge.pyc", "app.pyc"],
        "kind": "binary",
        "ext": "pyc",
        "mime": "application/octet-stream",
        "magic": ["cb 0d 0d 0a 00 00 00 00", "a7 0d 0d 0a 00 00 00 00", "55 0d 0d 0a 00 00 00 00"],
        "probe": [
            "notes: marshal code object, Python 3 bytecode",
            "notes: PyInstaller extracted archive with PYZ/struct entries",
        ],
        "tools": ["pycdc", "uncompyle6", "decompyle3", "pyinstxtractor", "dis", "010 Editor"],
        "hints_zh": ["Python 字节码", "pyc 反编译", "字节码文件"],
        "hints_en": ["python bytecode", "pyc file", "decompile python"],
    },
    {
        "id": "memory",
        "patterns": [r"内存", r"memory", r"volatility", r"\bmem\b", r"memory dump", r"内存镜像", r"内存转储", r"磁盘", r"disk image", r"\.img\b"],
        "files": ["memory.dmp", "mem.raw", "win10.raw", "disk.img", "memory.raw"],
        "kind": "binary",
        "ext": "raw",
        "mime": "application/octet-stream",
        "magic": ["50 41 47 45 44 55 4d 50", "45 4c 46 43 4f 52 45"],
        "probe": [
            "notes: memory image, windows profile Win10x64_19041, size=2.0GB",
            "notes: raw memory dump, strings include cmdline and process list",
        ],
        "tools": ["volatility", "volatility3", "strings", "winpmem", "photorec"],
        "hints_zh": ["内存取证", "内存镜像", "磁盘镜像"],
        "hints_en": ["memory forensics", "memory dump", "disk image"],
    },
    {
        "id": "office_docx",
        "patterns": [r"\bdocx\b", r"\bxlsx\b", r"\bpptx\b", r"\bdocm\b", r"\bxlsm\b", r"\bpptm\b", r"\boffice\b", r"\bword\b", r"\bexcel\b", r"\bppt\b"],
        "files": ["report.docx", "sheet.xlsx", "slides.pptx", "invoice.docx", "macro.docm"],
        "kind": "archive",
        "ext": "docx",
        "mime": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "magic": ["50 4b 03 04 14 00 06 00 08 00"],
        "probe": [
            "archive: format=zip entry_count=11 truncated=false encrypted=unknown entries=[word/document.xml, word/vbaProject.bin, _rels/.rels, [Content_Types].xml]",
            "archive: format=zip entry_count=8 truncated=false encrypted=unknown entries=[xl/workbook.xml, xl/macros.bin, docProps/core.xml]",
        ],
        "tools": ["unzip", "olevba", "msoffcrypto-tool", "libreoffice", "010 Editor", "exiftool"],
        "hints_zh": ["Office 文档", "宏文档", "文档隐写"],
        "hints_en": ["office document", "docx file", "macro document"],
    },
    {
        "id": "office_ole",
        "patterns": [r"\bdoc\b", r"\bxls\b", r"\bppt\b", r"\bole\b", r"\boffice\b", r"\bword\b", r"\bexcel\b"],
        "files": ["old.doc", "data.xls", "slides.ppt", "report.doc"],
        "kind": "binary",
        "ext": "doc",
        "mime": "application/msword",
        "magic": ["d0 cf 11 e0 a1 b1 1a e1"],
        "probe": ["notes: OLE compound file, streams WordDocument/1Table/Macros"],
        "tools": ["olevba", "oletools", "libreoffice", "010 Editor"],
        "hints_zh": ["OLE 文档", "旧版 Office 文件"],
        "hints_en": ["ole compound file", "legacy office document"],
    },
    {
        "id": "text_cipher",
        "patterns": [r"base64", r"\bhex\b", r"十六进制", r"编码", r"encoding", r"unicode", r"摩斯", r"morse", r"凯撒", r"caesar", r"维吉尼亚", r"vigenere", r"栅栏", r"培根", r"古典密码", r"cipher", r"密文", r"加密", r"\bxor\b", r"\brsa\b", r"\baes\b", r"\bdes\b", r"crypto", r"密码", r"\bpem\b", r"公钥", r"私钥", r"替换密码", r"\brot13\b", r"atbash", r"base32", r"base58", r"群码", r"编码转换"],
        "files": ["cipher.txt", "message.txt", "output.txt", "flag.enc", "secret.txt", "data.bin"],
        "kind": "text",
        "ext": "txt",
        "mime": "text/plain",
        "magic": [""],
        "probe": [
            "text: encoding=utf-8 lines=3 chars=128 words=12 utf8=true printable_ratio=0.998",
            "text: encoding=utf-8 lines=1 chars=256 words=1 utf8=true printable_ratio=1.000",
            "notes: printable ASCII letters and digits only",
        ],
        "tools": ["cyberchef", "python", "quipqiup", "dcode", "hashcat", "openssl"],
        "hints_zh": ["编码文本", "密文", "古典密码", "密码学"],
        "hints_en": ["ciphertext", "encoded text", "cryptography"],
    },
    {
        "id": "pem",
        "patterns": [r"\brsa\b", r"\bpem\b", r"公钥", r"私钥", r"modulus", r"pubkey", r"key\.pub"],
        "files": ["pub.pem", "private.pem", "key.pub", "public.key"],
        "kind": "text",
        "ext": "pem",
        "mime": "text/plain",
        "magic": ["2d 2d 2d 2d 2d 42 45 47 49 4e 20 50 55 42 4c 49 43 20 4b 45 59 2d 2d 2d 2d 2d"],
        "probe": ["text: encoding=utf-8 lines=12 chars=450 words=40 utf8=true printable_ratio=0.999"],
        "tools": ["openssl", "RsaCtfTool", "factordb", "python"],
        "hints_zh": ["公钥文件", "RSA 密钥", "PEM 文件"],
        "hints_en": ["public key", "pem file", "rsa key"],
    },
    {
        "id": "web_source",
        "patterns": [r"\bweb\b", r"\bhttp\b", r"sql注入", r"sql 注入", r"\bsqli\b", r"\bxss\b", r"\bcsrf\b", r"web漏洞", r"\burl\b", r"网页", r"\bphp\b", r"\bburp\b", r"\bssrf\b", r"\bxxe\b"],
        "files": ["index.php", "app.py", "source.zip", "www.zip", "site.zip", "login.php"],
        "kind": "text",
        "ext": "php",
        "mime": "text/x-php",
        "magic": [""],
        "probe": [
            "text: encoding=utf-8 lines=86 chars=2140 words=240 utf8=true printable_ratio=0.999",
            "notes: HTML form, login endpoint, query parameter id",
        ],
        "tools": ["burp", "sqlmap", "curl", "ffuf", "dirsearch", "python"],
        "hints_zh": ["Web 源码", "网页文件", "Web 漏洞"],
        "hints_en": ["web source code", "website file", "web vulnerability"],
    },
    {
        "id": "web_archive",
        "patterns": [r"\bweb\b", r"\bsql注入\b", r"\bsqli\b", r"\bxss\b", r"\bcsrf\b", r"web漏洞", r"\bssrf\b", r"\bxxe\b", r"\bhttp\b"],
        "files": ["www.zip", "source.zip", "backup.tar.gz", "web.zip"],
        "kind": "archive",
        "ext": "zip",
        "mime": "application/zip",
        "magic": ["50 4b 03 04 14 00 00 00 08 00"],
        "probe": [
            "archive: format=zip entry_count=23 truncated=false encrypted=unknown entries=[index.php, login.php, upload/, config/db.php, flag.php]",
        ],
        "tools": ["unzip", "burp", "sqlmap", "php", "grep", "audit"],
        "hints_zh": ["网站源码", "Web 附件"],
        "hints_en": ["web source archive", "website backup"],
    },
    {
        "id": "osint",
        "patterns": [r"\bosint\b", r"开源情报", r"信息搜集", r"情报搜集", r"社工", r"social engineering", r"google dork", r"google hacking"],
        "files": ["notes.txt", "clue.txt", "target.txt", "profile.md"],
        "kind": "text",
        "ext": "txt",
        "mime": "text/plain",
        "magic": [""],
        "probe": ["notes: username, email, domain, social account, public profile"],
        "tools": ["google", "whois", "sherlock", "theHarvester", "exiftool", "shodan", "wayback"],
        "hints_zh": ["开源情报", "信息搜集", "社工信息"],
        "hints_en": ["osint", "open source intelligence", "information gathering"],
    },
    {
        "id": "audio",
        "patterns": [r"\bwav\b", r"\bmp3\b", r"\bflac\b", r"\bogg\b", r"音频", r"\baudio\b", r"声音", r"频谱"],
        "files": ["audio.wav", "sound.mp3", "record.wav", "voice.ogg"],
        "kind": "binary",
        "ext": "wav",
        "mime": "audio/wav",
        "magic": ["52 49 46 46 24 08 00 00 57 41 56 45", "49 44 33 03 00 00 00 00"],
        "probe": ["notes: audio waveform, sample rate 44100, stereo; check spectrogram"],
        "tools": ["audacity", "sox", "ffmpeg", "sonic-visualiser", "spectrogram"],
        "hints_zh": ["音频隐写", "频谱图", "音频文件"],
        "hints_en": ["audio file", "audio steganography", "spectrogram"],
    },
    {
        "id": "sqlite",
        "patterns": [r"\bsqlite\b", r"数据库文件", r"database file", r"\.db\b"],
        "files": ["data.db", "app.sqlite", "challenge.db", "users.db"],
        "kind": "binary",
        "ext": "db",
        "mime": "application/vnd.sqlite3",
        "magic": ["53 51 4c 69 74 65 20 66 6f 72 6d 61 74 20 33 00"],
        "probe": ["notes: SQLite 3 database, tables users/notes/flags"],
        "tools": ["sqlite3", "DB Browser", "python", "strings"],
        "hints_zh": ["数据库文件", "SQLite 数据"],
        "hints_en": ["sqlite database", "database file"],
    },
    {
        "id": "wasm",
        "patterns": [r"\bwasm\b", r"webassembly"],
        "files": ["module.wasm", "challenge.wasm", "app.wasm"],
        "kind": "binary",
        "ext": "wasm",
        "mime": "application/wasm",
        "magic": ["00 61 73 6d 01 00 00 00"],
        "probe": ["notes: WebAssembly module, exports check_flag"],
        "tools": ["wasm2wat", "wasm-decompile", "wabt", "chrome devtools"],
        "hints_zh": ["WebAssembly 模块", "wasm 逆向"],
        "hints_en": ["webassembly module", "wasm binary"],
    },
    {
        "id": "jar",
        "patterns": [r"\bjar\b", r"\bjava\b", r"\.class\b", r"jd-gui"],
        "files": ["app.jar", "Main.class", "challenge.jar"],
        "kind": "archive",
        "ext": "jar",
        "mime": "application/java-archive",
        "magic": ["50 4b 03 04 14 00 08 00 08 00", "ca fe ba be 00 00 00 34"],
        "probe": ["archive: format=zip entry_count=15 truncated=false encrypted=unknown entries=[META-INF/MANIFEST.MF, com/example/Main.class]"],
        "tools": ["jadx", "jd-gui", "javap", "cfr", "fernflower"],
        "hints_zh": ["Java 字节码", "JAR 包", "Java 逆向"],
        "hints_en": ["java archive", "java class", "jar reverse"],
    },
    {
        "id": "firmware",
        "patterns": [r"固件", r"firmware", r"\buart\b", r"\bjtag\b", r"\bspi\b", r"硬件", r"\biot\b"],
        "files": ["firmware.bin", "dump.bin", "flash.bin"],
        "kind": "binary",
        "ext": "bin",
        "mime": "application/octet-stream",
        "magic": ["", "27 05 19 56"],
        "probe": ["notes: firmware image, UART console, ARM little-endian, squashfs"],
        "tools": ["binwalk", "firmware-mod-kit", "strings", "ghidra", "flashrom"],
        "hints_zh": ["固件分析", "嵌入式固件"],
        "hints_en": ["firmware image", "embedded device"],
    },
    {
        "id": "blockchain",
        "patterns": [r"solidity", r"ethereum", r"\bevm\b", r"智能合约", r"区块链", r"blockchain", r"web3", r"\.sol\b", r"foundry", r"hardhat", r"\bslither\b", r"\bdefi\b", r"\bopcode\b"],
        "files": ["contract.sol", "Challenge.sol", "Vault.sol", "Token.sol", "Setup.sol"],
        "kind": "text",
        "ext": "sol",
        "mime": "text/plain",
        "magic": [""],
        "probe": [
            "text: encoding=utf-8 lines=140 chars=3200 words=260 utf8=true printable_ratio=0.998",
            "notes: Solidity source, pragma solidity ^0.8.20, contract with payable/fallback function",
            "notes: EVM bytecode, function selectors, storage slots",
        ],
        "tools": ["foundry", "forge", "cast", "anvil", "hardhat", "web3.py", "etherscan", "slither"],
        "hints_zh": ["智能合约", "区块链合约", "Solidity 源码"],
        "hints_en": ["smart contract", "solidity source", "blockchain challenge"],
    },
    {
        "id": "ai_ml",
        "patterns": [r"prompt injection", r"提示词注入", r"\bllm\b", r"大模型", r"大语言模型", r"machine learning", r"机器学习", r"\bai\b", r"\bml\b", r"模型权重", r"model weights?", r"pickle", r"adversarial", r"对抗样本", r"jailbreak", r"越狱", r"\bagent\b", r"\btransformer\b", r"神经网络"],
        "files": ["model.pkl", "chatbot.py", "llm_app.py", "agent.py", "prompt.txt", "weights.pt", "classifier.py"],
        "kind": "text",
        "ext": "py",
        "mime": "text/x-python",
        "magic": ["", "80 04 95 1e 00 00 00 00"],
        "probe": [
            "text: encoding=utf-8 lines=90 chars=2400 words=220 utf8=true printable_ratio=0.999",
            "notes: LLM application, system prompt, chat endpoint, tool calling",
            "notes: model weights / pickle file, PyTorch state dict",
        ],
        "tools": ["python", "pickle", "torch", "requests", "curl", "transformers", "pwntools"],
        "hints_zh": ["AI/ML 安全", "提示词注入", "模型安全"],
        "hints_en": ["ai ml security", "prompt injection", "model file"],
    },
    {
        "id": "generic_bin",
        "patterns": [],
        "files": ["challenge.bin", "unknown.bin", "data.bin", "attachment.bin", "sample.dat"],
        "kind": "binary",
        "ext": "bin",
        "mime": "application/octet-stream",
        "magic": [""],
        "probe": [
            "notes: unknown binary blob, no signature detected",
            "notes: raw bytes, entropy=7.91",
        ],
        "tools": ["010 Editor", "binwalk", "file", "strings", "hexdump"],
        "hints_zh": ["未知二进制文件", "二进制样本"],
        "hints_en": ["unknown binary", "binary blob"],
    },
    {
        "id": "generic_text",
        "patterns": [],
        "files": ["notes.txt", "input.txt", "readme.txt", "data.txt", "output.txt"],
        "kind": "text",
        "ext": "txt",
        "mime": "text/plain",
        "magic": [""],
        "probe": ["text: encoding=utf-8 lines=5 chars=180 words=20 utf8=true printable_ratio=0.999"],
        "tools": ["cat", "grep", "python", "editor"],
        "hints_zh": ["文本材料", "未知文本内容"],
        "hints_en": ["text file", "plain text"],
    },
    {
        "id": "web_generic",
        "patterns": [],
        "files": ["source.zip", "index.php", "www.tar.gz", "backup.zip"],
        "kind": "archive",
        "ext": "zip",
        "mime": "application/zip",
        "magic": ["50 4b 03 04 14 00 00 00"],
        "probe": ["archive: format=zip entry_count=10 truncated=false encrypted=unknown entries=[index.php, config.php, upload/]"],
        "tools": ["unzip", "grep", "curl", "burp"],
        "hints_zh": ["网页源码", "站点备份"],
        "hints_en": ["web source", "website archive"],
    },
]

FALLBACK_BY_CATEGORY = [
    (r"web", ["web_generic", "web_source", "web_archive"]),
    (r"pwn|reverse|rev|binary", ["elf"]),
    (r"crypto|密码", ["text_cipher", "pem"]),
    (r"forensic|取证", ["memory", "pcap"]),
    (r"mobile|android", ["apk"]),
    (r"blockchain|区块链|智能合约", ["blockchain"]),
    (r"ai-ml|ai_ml|\bai\b|machine learning|机器学习|模型", ["ai_ml"]),
    (r"misc|stego|隐写", ["generic_text", "generic_bin"]),
]

# ---------------------------------------------------------------------------
# Negative (no-match) query bank
# ---------------------------------------------------------------------------

OOD_QUERIES = [
    "今天天气怎么样？周末适合去郊游吗",
    "how to bake a chocolate cake at home",
    "best pizza dough recipe with olive oil",
    "2026 football league match results and standings",
    "how to train a puppy to sit and stay",
    "autumn travel itinerary in Kyoto Japan",
    "guitar chords for a pop song chorus",
    "how to knit a wool scarf for beginners",
    "stock market portfolio diversification advice",
    "growing tomatoes on a sunny balcony",
    "history of the Roman Empire timeline",
    "solve quadratic equations step by step",
    "recommend a good science fiction movie",
    "how to renew a passport and visa documents",
    "car engine oil change maintenance schedule",
    "yoga poses for lower back pain relief",
    "write a short poem about autumn leaves",
    "Chinese dumpling filling recipe with pork and cabbage",
    "difference between espresso and americano coffee",
    "how to plan a birthday party for kids",
    "classical music concert schedule this weekend",
    "home workout routine without equipment",
    "how to fix a leaking kitchen faucet",
    "hotel booking tips for a family vacation",
    "what is the capital city of Australia",
    "how to improve sleep quality and reduce stress",
    "makeup tutorial for a natural look",
    "mountain hiking gear checklist for winter",
    "how to care for indoor succulent plants",
    "famous painters of the Renaissance period",
    "how to write a cover letter for a job",
    "best board games for family gatherings",
    "如何制作红烧肉才软烂入味",
    "周末去哪家火锅店排队少",
    "猫咪掉毛严重应该怎么办",
    "推荐几部适合全家看的动画电影",
    "怎样快速提高英语口语水平",
    "年假去云南旅游的最佳路线",
    "咖啡拉花的基本技巧有哪些",
    "怎么给多肉植物换盆和浇水",
]

AMBIGUOUS_QUERIES = [
    "附件是一个未知文件，请帮忙看看怎么入手",
    "filename: challenge.bin\nkind: binary\nextension: bin\nnotes: solve this challenge",
    "filename: unknown\nkind: unknown\nnotes: no description provided",
    "这个题目没有给什么提示，flag 格式也未知",
    "a CTF challenge file with no description or hints",
    "unknown binary blob, please identify what it is",
    "random bytes: 3f a1 9c 07 55 2e 8b 10 44 aa 19 cc",
    "filename: sample.txt\nkind: text\nextension: txt\ncontent: hello world",
    "help me solve this CTF task, there is an attachment",
    "请分析这个附件，里面可能有 flag",
    "filename: data.dat\nkind: binary\nnotes: generic file",
    "empty file, size=0 bytes",
    "hello world program output",
    "filename: misc_challenge.zip\nkind: archive\nnotes: unknown content",
    "题目描述很少，只有一个文件名 flag.txt",
    "some bytes and strings, no obvious hints",
]


# ---------------------------------------------------------------------------
# Generic helpers
# ---------------------------------------------------------------------------


def seeded_rng(seed: int, *parts: Any) -> random.Random:
    key = "|".join([str(seed)] + [str(p) for p in parts])
    return random.Random(int.from_bytes(sha256_text(key).encode("utf-8")[:8], "big"))


def pick(rng: random.Random, seq: Sequence[Any], default: Any = None) -> Any:
    if not seq:
        return default
    return seq[rng.randrange(len(seq))]


def clean_clue(value: str) -> str:
    return normalize_whitespace(value).strip(" ，。；;,.!?！？")


def split_sentences(text: str) -> List[str]:
    parts = re.split(r"[。；;!\n!?？]+|(?<=[a-z0-9])\.\s+", text or "")
    return [p.strip() for p in parts if len(p.strip()) >= 8]


def sample_keywords(entry: Dict[str, Any], rng: random.Random, k: int) -> List[str]:
    kws = [kw for kw in entry.get("keywords", []) if kw.strip()]
    if not kws:
        kws = [w for w in re.split(r"\s+", entry.get("title", "")) if w]
    if not kws:
        kws = [entry["id"]]
    # Prefer shorter keywords but add some randomness; sample without replacement.
    shuffled = kws[:]
    rng.shuffle(shuffled)
    weighted = sorted(shuffled, key=lambda kw: (len(kw) > 28, rng.random()))
    chosen: List[str] = []
    for kw in weighted:
        if kw not in chosen:
            chosen.append(kw)
        if len(chosen) >= k:
            break
    return chosen


def corrupt_token(rng: random.Random, token: str) -> str:
    """Introduce a realistic typo/format noise into a keyword."""
    if not token:
        return token
    # Add whitespace noise for short tokens sometimes.
    if len(token) <= 4 and rng.random() < 0.35:
        idx = rng.randrange(1, len(token))
        return token[:idx] + " " + token[idx:]
    ops = ["swap", "drop", "dup", "sub", "space"]
    for _ in range(6):
        op = pick(rng, ops)
        chars = list(token)
        if op == "swap" and len(chars) >= 4:
            idx = rng.randrange(len(chars) - 1)
            if chars[idx].isalnum() and chars[idx + 1].isalnum():
                chars[idx], chars[idx + 1] = chars[idx + 1], chars[idx]
        elif op == "drop" and len(chars) >= 3:
            idx = rng.randrange(len(chars))
            del chars[idx]
        elif op == "dup" and len(chars) >= 3:
            idx = rng.randrange(len(chars))
            chars.insert(idx, chars[idx])
        elif op == "sub" and len(chars) >= 3:
            idx = rng.randrange(len(chars))
            if chars[idx].lower() in "aeiou":
                chars[idx] = pick(rng, list("aeiou"))
            elif chars[idx].isalpha():
                chars[idx] = pick(rng, list("aeioursn"))
        elif op == "space" and len(token) >= 4:
            idx = rng.randrange(1, len(chars))
            result = "".join(chars[:idx]) + " " + "".join(chars[idx:])
            if result.strip() and result != token:
                return result
        candidate = "".join(chars)
        if candidate and candidate != token:
            return candidate
    return token


def random_noise_hex(rng: random.Random, n_bytes: int = 8) -> str:
    # Avoid producing a known signature by construction: first byte repeated checks omitted.
    return " ".join(f"{rng.randrange(256):02x}" for _ in range(n_bytes))


def entry_clue_corpus(entry: Dict[str, Any]) -> str:
    parts = [
        entry.get("title", ""),
        entry.get("summary", ""),
        " ".join(entry.get("keywords", [])),
        entry.get("excerpt", ""),
        entry.get("category", ""),
        " ".join(entry.get("commands", [])),
    ]
    return "\n".join(parts)


def _pattern_score(pattern: str, main_corpus: str, kw_corpus: str) -> float:
    def _matches(text: str) -> bool:
        try:
            return re.search(pattern, text, flags=re.IGNORECASE) is not None
        except re.error:
            return pattern.lower() in text

    score = 0.0
    if _matches(main_corpus):
        score += 2.0
    if _matches(kw_corpus):
        score += 1.0
    return score


def profile_scores(entry: Dict[str, Any]) -> List[Tuple[float, Dict[str, Any]]]:
    """Score how well each artifact profile matches an entry.

    Title/summary/excerpt/category matches count double; keyword/command matches
    count once. Patterns are counted at most once per corpus part, so entries
    mentioning a topic in passing do not outrank the entry's actual subject.
    """
    main_corpus = "\n".join(
        [
            entry.get("title", ""),
            entry.get("summary", ""),
            entry.get("excerpt", ""),
            entry.get("category", ""),
            " ".join(entry.get("fingerprints", [])),
            " ".join(entry.get("highlights", [])),
        ]
    ).lower()
    kw_corpus = "\n".join(
        [
            " ".join(entry.get("keywords", [])),
            " ".join(entry.get("commands", [])),
            " ".join(entry.get("tags", [])),
        ]
    ).lower()
    scored: List[Tuple[float, Dict[str, Any]]] = []
    for order, profile in enumerate(PROFILES):
        if not profile["patterns"]:
            continue
        score = sum(_pattern_score(pat, main_corpus, kw_corpus) for pat in profile["patterns"])
        if score > 0:
            scored.append((score, order, profile))  # type: ignore[arg-type]
    scored.sort(key=lambda item: (-item[0], item[1]))  # type: ignore[index]
    return [(score, profile) for score, _, profile in scored]  # type: ignore[misc]


SPECIFIC_PROFILE_IDS = {
    p["id"] for p in PROFILES if p["patterns"]
}


def match_profiles(entry: Dict[str, Any]) -> List[Dict[str, Any]]:
    """Return profiles close enough to the top match to generate diverse variants."""
    scored = profile_scores(entry)
    if scored:
        top = scored[0][0]
        # Keep only profiles scoring >= 75% of the top match (max 3) so a ZIP
        # entry is not queried as RAR merely because it lists rar in keywords.
        kept = [(s, p) for s, p in scored if s >= max(1.0, top * 0.75)][:3]
        if kept:
            return [p for _, p in kept]
    category = (entry.get("category") or "").lower()
    title = entry.get("title", "").lower()
    for pat, ids in FALLBACK_BY_CATEGORY:
        if re.search(pat, category) or re.search(pat, title):
            cands = [p for p in PROFILES if p["id"] in ids]
            if cands:
                return cands
    return [p for p in PROFILES if p["id"] in ("generic_bin", "generic_text", "web_generic")]


def choose_profile(matched: List[Dict[str, Any]], rng: random.Random) -> Dict[str, Any]:
    # All profiles in ``matched`` already passed the proximity threshold; pick
    # randomly so entries covering several formats get diverse probes.
    return matched[rng.randrange(len(matched))] if matched else PROFILES[-1]


def format_probe_lines(profile: Dict[str, Any], filename: str, extension: str, kind: str, mime: str) -> List[str]:
    lines = [f"filename: {filename}"]
    if kind:
        lines.append(f"kind: {kind}")
    if extension:
        lines.append(f"extension: {extension}")
    if mime:
        lines.append(f"mime: {mime}")
    return lines


def fill_probe(probe: str) -> str:
    return probe


def entry_snippets(entry: Dict[str, Any]) -> List[str]:
    snippets: List[str] = []
    for key in ("excerpt", "summary"):
        for sentence in split_sentences(entry.get(key, "")):
            if 10 <= len(sentence) <= 140:
                snippets.append(sentence)
    for item in entry.get("highlights", []):
        item = item.strip()
        if 10 <= len(item) <= 140 and item not in snippets:
            snippets.append(item)
    if not snippets:
        kws = entry.get("keywords", [])
        if kws:
            snippets.append("、".join(kws[:4]))
    return snippets


def build_query_texts(entry: Dict[str, Any], rng: random.Random) -> List[Tuple[str, str]]:
    """Return list of (query_type, query_text) for one KB entry."""
    matched = match_profiles(entry)
    profile = choose_profile(matched, rng)
    filename = pick(rng, profile["files"])
    kind = profile.get("kind", "binary")
    extension = profile.get("ext", "")
    mime = profile.get("mime", "")
    magic = pick(rng, [m for m in profile.get("magic", [""]) if m] or [""])
    probe_line = pick(rng, profile.get("probe", [""]))
    hints_zh = profile.get("hints_zh", [])
    hints_en = profile.get("hints_en", [])
    tools = profile.get("tools", [])
    tool = pick(rng, tools)
    snippets = entry_snippets(entry)
    snippet = pick(rng, snippets, clean_clue(entry.get("title", entry["id"])))
    snippet = truncate_text(snippet, 110)

    queries: List[Tuple[str, str]] = []

    def add(qtype: str, text: str) -> None:
        # Preserve probe-style line breaks (matches Rust build_query_text) while
        # collapsing runs of spaces within each line.
        lines = [re.sub(r"[ \t]+", " ", line).strip() for line in text.splitlines()]
        text = "\n".join(line for line in lines if line)
        if not text:
            return
        kb_id = entry["id"]
        # Never leak the internal kb id into the query text.
        if kb_id and kb_id.lower() in text.lower():
            text = re.sub(re.escape(kb_id), "", text, flags=re.IGNORECASE).strip()
        if text:
            queries.append((qtype, text))

    # 1) probe_short x2
    for i in range(2):
        kws = sample_keywords(entry, rng, rng.choice([2, 3, 4]))
        lines = format_probe_lines(profile, filename, extension, kind, mime)
        note_bits = kws[:]
        if i == 1 and hints_zh:
            note_bits.append(pick(rng, hints_zh))
        lines.append("notes: " + ", ".join(note_bits))
        add("probe_short", "\n".join(lines))

    # 2) probe_full x2
    for i in range(2):
        kws = sample_keywords(entry, rng, rng.choice([2, 3]))
        lines = format_probe_lines(profile, filename, extension, kind, mime)
        if probe_line:
            lines.append(probe_line)
        if magic:
            lines.append(f"magic: {magic}")
        if i == 0 and hints_zh:
            lines.append("notes: " + pick(rng, hints_zh) + "，" + "、".join(kws))
        else:
            lines.append("notes: " + ", ".join(kws))
        add("probe_full", "\n".join(lines))

    # 3) keyword_short x2
    for i in range(2):
        kws = sample_keywords(entry, rng, rng.choice([1, 2, 3]))
        if i == 0:
            text = " ".join(kws)
        else:
            templates = [
                "{kw} 怎么分析",
                "CTF {kw} 相关题目",
                "{kw} 资料",
                "求助：{kw}",
                "lookup: {kw}",
            ]
            text = pick(rng, templates).format(kw=" ".join(kws))
        add("keyword_short", text)

    # 4) keyword_long
    kws = sample_keywords(entry, rng, rng.choice([4, 5, 6]))
    templates = [
        "遇到一道题，涉及 {kws}，应该查哪类知识？",
        "附件涉及的考点可能有：{kws}",
        "材料线索: {kws}",
        "Challenge involves {kws}; which CTF technique reference applies?",
    ]
    add("keyword_long", pick(rng, templates).format(kws="、".join(kws) if rng.random() < 0.6 else ", ".join(kws)))

    # 5) summary_paraphrase x2
    for i in range(2):
        src = snippet if i == 0 else pick(rng, snippets, snippet)
        src = truncate_text(src, 120)
        if i == 0:
            templates = [
                "附件材料里出现了这样的线索：{s}。这可能涉及哪方面知识？",
                "题目描述：{s} 请问应该参考哪条 CTF 知识？",
                "从材料中观察到：{s}",
                "资料片段：{s}，这属于什么类型的问题？",
            ]
            add("summary_paraphrase", pick(rng, templates).format(s=src))
        else:
            kw = sample_keywords(entry, rng, 1)[0]
            templates = [
                "A CTF file has the following property: {s}. Clue: {kw}",
                "Notes about the material: {s} Related topic: {kw}",
                "The attachment shows: {s}. What knowledge entry is relevant ({kw})?",
            ]
            add("summary_paraphrase", pick(rng, templates).format(s=src, kw=kw))

    # 6) magic_clue
    if magic:
        templates = [
            "文件头字节为 {m}，请判断可能的文件类型和考点",
            "hex dump starts with {m}; what file format and CTF topic?",
            "magic: {m} filename: {f}",
            "binwalk/hex 视图里开头是 {m}，接下来查哪类知识？",
        ]
        add("magic_clue", pick(rng, templates).format(m=magic, f=filename))
    else:
        kws = sample_keywords(entry, rng, 2)
        noise = random_noise_hex(rng, 8)
        add("magic_clue", f"文件头: {noise}，strings 里出现 {'、'.join(kws)}，这是什么类型的材料？")

    # 7) typo query
    kws = sample_keywords(entry, rng, rng.choice([2, 3]))
    typo_kws = [corrupt_token(rng, kw) if rng.random() < 0.8 else kw for kw in kws]
    if rng.random() < 0.5 and hints_en:
        add("typo", f"{hints_en[0].lower()} clue: {', '.join(typo_kws)}")
    else:
        add("typo", f"附件线索：{' '.join(typo_kws)}，是哪种题型？")

    # 8) mixed_lang
    kw_zh = sample_keywords(entry, rng, 1)[0]
    kw_en = pick(rng, [k for k in entry.get("keywords", []) if re.search(r"[A-Za-z]", k)] or [kw_zh])
    h_en = pick(rng, hints_en, kind)
    h_zh = pick(rng, hints_zh, "")
    templates = [
        "这个 {file} 里有 {kw_en} 的痕迹，感觉是 {h_zh} 类题目",
        "attachment is a {kind} file ({file}), clues: {kw_en}, {kw_zh}; looks like {h_en}",
        "做了一个 {h_zh} 方向的题，遇到 {kw_en} / {kw_zh}，该看哪条知识？",
        "filename: {file}, notes: {kw_zh} {kw_en}, kind: {kind}",
    ]
    add("mixed_lang", pick(rng, templates).format(file=filename, kind=kind, kw_en=kw_en, kw_zh=kw_zh, h_zh=h_zh or "未知", h_en=h_en or "ctf"))

    # 9) weak_short
    choices = [
        lambda: pick(rng, entry.get("keywords", [entry["title"]])),
        lambda: f"文件 {filename}",
        lambda: f"看看这个 {extension or '无后缀'} 文件",
        lambda: pick(rng, hints_zh, entry.get("title", "")),
        lambda: pick(rng, entry.get("keywords", [entry["title"]])) + "？",
    ]
    add("weak_short", pick(rng, choices)())

    # 10) natural_scenario
    scenario_templates = [
        "做 CTF 时拿到一个 {file}，用 {tool} 打开后看到 {clue}，下一步该参考哪条知识？",
        "A teammate sent a {kind} file named {file}. Using {tool} reveals {clue}. Which technique should we study?",
        "题目附件 {file}，{tool} 初步查看发现 {clue}，这像哪类 CTF 题？",
    ]
    clue = "、".join(sample_keywords(entry, rng, 2))
    add("natural_scenario", pick(rng, scenario_templates).format(file=filename, kind=kind, tool=tool, clue=clue))

    # 11) filename_only
    filename_templates = [
        "filename: {file}",
        "文件 {file}，没有别的提示",
        "attachment {file}",
    ]
    add("filename_only", pick(rng, filename_templates).format(file=filename))

    # 12) content_clue
    content_templates = [
        "content: {s}",
        "附件内容片段：{s}",
        "材料里的关键句：{s}，请判断考点",
        "text excerpt from attachment: {s}",
    ]
    add("content_clue", pick(rng, content_templates).format(s=snippet))

    # 13) fingerprint_clue: reuse the KB's concise fingerprint strings as clues
    # (filtering out the entry title so the query is not a verbatim title copy).
    fps = [
        fp.strip()
        for fp in entry.get("fingerprints", [])
        if fp and fp.strip() and fp.strip().lower() != (entry.get("title") or "").strip().lower()
        and (not entry["id"] or entry["id"].lower() not in fp.lower())
    ]
    if fps:
        rng.shuffle(fps)
        fp_bits = fps[: rng.choice([1, 2])]
        fp_templates = [
            "指纹线索：{fp}",
            "material clues: {fp}; filename: {file}",
            "附件初步检查得到：{fp}，应该参考哪条知识？",
            "notes: {fp}; kind: {kind}",
        ]
        add(
            "fingerprint_clue",
            pick(rng, fp_templates).format(fp="；".join(fp_bits), file=filename, kind=kind),
        )

    # Extra probe variant using a second matched profile when available, to cover
    # entries with several possible material types.
    if len(matched) > 1:
        other = pick(rng, [p for p in matched if p["id"] != profile["id"]] or [profile])
        ofile = pick(rng, other["files"])
        okind = other.get("kind", "binary")
        oext = other.get("ext", "")
        omime = other.get("mime", "")
        kws = sample_keywords(entry, rng, 2)
        lines = format_probe_lines(other, ofile, oext, okind, omime)
        probe = pick(rng, other.get("probe", [""]))
        if probe:
            lines.append(probe)
        lines.append("notes: " + ", ".join(kws))
        add("probe_alt", "\n".join(lines))

    # Deduplicate identical texts within the entry while preserving order.
    seen = set()
    unique: List[Tuple[str, str]] = []
    for qtype, text in queries:
        key = text.strip()
        if key and key not in seen:
            seen.add(key)
            unique.append((qtype, text))
    return unique


# ---------------------------------------------------------------------------
# Hard negatives
# ---------------------------------------------------------------------------


def lexical_tokens(text: str) -> set:
    text = text.lower()
    tokens = set(re.findall(r"[a-z0-9_+#.-]{2,}", text))
    cjk = re.findall(r"[\u4e00-\u9fff]", text)
    for i in range(len(cjk) - 1):
        tokens.add(cjk[i] + cjk[i + 1])
    return tokens


def confusable_rank(entries: List[Dict[str, Any]]) -> Dict[str, List[str]]:
    token_sets = {e["id"]: lexical_tokens(build_kb_text(e) + " " + " ".join(e.get("keywords", []))) for e in entries}
    result: Dict[str, List[str]] = {}
    for entry in entries:
        target = token_sets[entry["id"]]
        scored: List[Tuple[float, str]] = []
        for other in entries:
            if other["id"] == entry["id"]:
                continue
            other_tokens = token_sets[other["id"]]
            union = len(target | other_tokens)
            score = (len(target & other_tokens) / union) if union else 0.0
            if other.get("category") and other.get("category") == entry.get("category"):
                score += 0.05
            scored.append((score, other["id"]))
        scored.sort(key=lambda pair: (-pair[0], pair[1]))
        result[entry["id"]] = [kb_id for _, kb_id in scored]
    return result


# ---------------------------------------------------------------------------
# Splitting
# ---------------------------------------------------------------------------


def allocate_quotas(categories: Dict[str, List[str]], total: int, rng: random.Random) -> Dict[str, int]:
    n = sum(len(v) for v in categories.values())
    if total <= 0 or n == 0:
        return {k: 0 for k in categories}
    raw = {k: len(v) * total / n for k, v in categories.items()}
    base = {k: int(raw[k]) for k in categories}
    remainder = total - sum(base.values())
    order = sorted(categories, key=lambda k: (-(raw[k] - base[k]), rng.random()))
    for k in order[:remainder]:
        base[k] += 1
    # Clamp to group sizes (cannot happen for total <= n, but keep safe).
    for k in base:
        base[k] = min(base[k], len(categories[k]))
    return base


def split_entries(entries: List[Dict[str, Any]], seed: int, dev_frac: float = 0.15, test_frac: float = 0.15):
    n = len(entries)
    if n < 4:
        raise ValueError(f"KB too small to split train/dev/test cleanly: {n} entries (need >= 4)")
    rng = random.Random(seed)
    by_cat: Dict[str, List[str]] = defaultdict(list)
    for entry in entries:
        by_cat[entry.get("category") or "(none)"].append(entry["id"])
    for ids in by_cat.values():
        ids.sort()
        rng.shuffle(ids)
    n_dev = max(1, round(n * dev_frac))
    n_test = max(1, round(n * test_frac))
    if n_dev + n_test >= n:
        n_dev = max(1, (n - 1) // 3)
        n_test = max(1, (n - 1) // 3)
    dev_q = allocate_quotas(by_cat, n_dev, rng)
    test_q = allocate_quotas(by_cat, n_test, rng)
    dev_ids: List[str] = []
    test_ids: List[str] = []
    train_ids: List[str] = []
    for cat in sorted(by_cat):
        ids = by_cat[cat]
        # ensure quotas leave at least one train entry in each category when possible
        dq = dev_q.get(cat, 0)
        tq = test_q.get(cat, 0)
        while dq + tq >= len(ids) and (dq > 0 or tq > 0):
            if dq >= tq and dq > 0:
                dq -= 1
            elif tq > 0:
                tq -= 1
        dev_ids.extend(ids[:dq])
        test_ids.extend(ids[dq : dq + tq])
        train_ids.extend(ids[dq + tq :])
    # Guarantee non-empty splits even with many tiny categories.
    all_ids = [e["id"] for e in entries]
    if not train_ids:
        train_ids.append(dev_ids.pop() if dev_ids else test_ids.pop())
    if not dev_ids:
        moved = train_ids.pop() if len(train_ids) > 1 else None
        if moved:
            dev_ids.append(moved)
    if not test_ids:
        moved = train_ids.pop() if len(train_ids) > 1 else None
        if moved:
            test_ids.append(moved)
    return set(train_ids), set(dev_ids), set(test_ids)


# ---------------------------------------------------------------------------
# External eval_queries.jsonl parsing
# ---------------------------------------------------------------------------

QUERY_KEYS = ["query", "text", "fingerprint", "input", "material", "prompt", "description", "query_text"]
TARGET_KEYS = ["target_kb_id", "expected_kb_id", "gold_kb_id", "target", "answer", "kb_id"]


def parse_external_eval(path: Path, kb_ids: set, split_map: Dict[str, str]):
    rows = read_jsonl(path, skip_invalid=True)
    out: List[Dict[str, Any]] = []
    dropped = 0
    duplicate = 0
    seen = set()
    for raw in rows:
        query = ""
        for key in QUERY_KEYS:
            value = raw.get(key)
            if isinstance(value, str) and value.strip():
                query = value.strip()
                break
        target = ""
        for key in TARGET_KEYS:
            value = raw.get(key)
            if isinstance(value, str) and value.strip():
                target = value.strip()
                break
        if not query or not target or target not in kb_ids:
            dropped += 1
            continue
        key = (query, target)
        if key in seen:
            duplicate += 1
            continue
        seen.add(key)
        qtype = raw.get("query_type") or raw.get("type") or raw.get("category") or "external"
        out.append(
            {
                "query": query,
                "target_kb_id": target,
                "query_type": str(qtype),
                "split": split_map.get(target, "unknown"),
                "source": "eval_queries",
            }
        )
    return out, {"input_rows": len(rows), "kept": len(out), "dropped": dropped, "duplicates": duplicate}


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=None, help="path to ctf_kb.jsonl (default data/knowledge/ctf_kb.jsonl)")
    parser.add_argument("--eval-queries", default=None, help="path to eval_queries.jsonl (default data/knowledge/eval_queries.jsonl)")
    parser.add_argument("--out-dir", default=None, help="output directory (default data/knowledge)")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--dev-frac", type=float, default=0.15)
    parser.add_argument("--test-frac", type=float, default=0.15)
    parser.add_argument("--max-train-entries", type=int, default=0, help="cap train entries (0 = all); dev/test unchanged")
    parser.add_argument("--hard-negatives", type=int, default=1, help="hard negatives sampled per train query (0-3)")
    parser.add_argument("--no-external", action="store_true", help="ignore eval_queries.jsonl")
    args = parser.parse_args(argv)

    kb_path = resolve_kb_path(args.kb)
    out_dir = resolve_data_dir(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    entries = load_kb_entries(kb_path)
    entries_by_id = {e["id"]: e for e in entries}
    kb_ids = set(entries_by_id)
    print(f"[prepare] KB: {kb_path} ({len(entries)} entries)")

    train_ids, dev_ids, test_ids = split_entries(entries, args.seed, args.dev_frac, args.test_frac)
    if args.max_train_entries and len(train_ids) > args.max_train_entries:
        train_sorted = sorted(train_ids)[: args.max_train_entries]
        train_ids = set(train_sorted)
    split_map = {}
    for kb_id in train_ids:
        split_map[kb_id] = "train"
    for kb_id in dev_ids:
        split_map[kb_id] = "dev"
    for kb_id in test_ids:
        split_map[kb_id] = "test"
    print(f"[prepare] split: train={len(train_ids)} dev={len(dev_ids)} test={len(test_ids)}")

    confusable = confusable_rank(entries)

    def make_positive_rows(ids: Iterable[str], split: str) -> List[Dict[str, Any]]:
        rows: List[Dict[str, Any]] = []
        for kb_id in sorted(ids):
            entry = entries_by_id[kb_id]
            rng = seeded_rng(args.seed, split, kb_id, GENERATOR_VERSION)
            generated = build_query_texts(entry, rng)
            # hard negatives from train entries only (and never the target)
            pool = confusable.get(kb_id, [])
            train_pool = [cid for cid in pool if cid in train_ids and cid != kb_id]
            hard_pool = train_pool[:3] if split == "train" else [cid for cid in pool if cid != kb_id][:3]
            for idx, (qtype, text) in enumerate(generated):
                hard_ids: List[str] = []
                if split == "train" and args.hard_negatives > 0 and train_pool:
                    k = min(args.hard_negatives, len(train_pool), 3)
                    # vary selection across queries but keep top confusables
                    start = idx % min(len(train_pool), 3)
                    rotated = train_pool[start:] + train_pool[:start]
                    hard_ids = rotated[:k]
                row = {
                    "query": text,
                    "target_kb_id": kb_id,
                    "query_type": qtype,
                    "split": split,
                    "source": "synthetic",
                    "hard_negative_ids": hard_ids,
                    "confusable_ids": hard_pool,
                }
                rows.append(row)
        return rows

    train_rows = make_positive_rows(sorted(train_ids), "train")
    dev_positive_rows = make_positive_rows(sorted(dev_ids), "dev")
    test_positive_rows = make_positive_rows(sorted(test_ids), "test")

    # Negatives: partition deterministic halves between dev and test.
    rng_neg = random.Random(args.seed + 1000)
    ood = OOD_QUERIES[:]
    ambig = AMBIGUOUS_QUERIES[:]
    rng_neg.shuffle(ood)
    rng_neg.shuffle(ambig)
    ood_dev, ood_test = ood[: len(ood) // 2], ood[len(ood) // 2 :]
    amb_dev, amb_test = ambig[: len(ambig) // 2], ambig[len(ambig) // 2 :]

    def negative_rows(items: Sequence[str], neg_type: str, split: str) -> List[Dict[str, Any]]:
        return [
            {
                "query": text,
                "target_kb_id": None,
                "query_type": f"negative_{neg_type}",
                "negative_type": neg_type,
                "split": split,
                "source": "synthetic",
                "is_negative": True,
                "hard_negative_ids": [],
                "confusable_ids": [],
            }
            for text in items
        ]

    dev_rows = dev_positive_rows + negative_rows(ood_dev, "ood", "dev") + negative_rows(amb_dev, "ambiguous", "dev")
    test_rows = test_positive_rows + negative_rows(ood_test, "ood", "test") + negative_rows(amb_test, "ambiguous", "test")

    # External eval_queries.jsonl
    eval_path: Optional[Path] = None
    if not args.no_external:
        eval_path = Path(args.eval_queries).expanduser() if args.eval_queries else DEFAULT_EVAL_QUERIES_PATH
        if not eval_path.exists() and not args.eval_queries:
            eval_path = None
    external_rows: List[Dict[str, Any]] = []
    external_stats: Dict[str, Any] = {"path": None, "present": False}
    if eval_path is not None and eval_path.exists():
        external_rows, external_stats = parse_external_eval(eval_path, kb_ids, split_map)
        external_stats["path"] = str(eval_path)
        external_stats["present"] = True
        external_stats["by_target_split"] = dict(Counter(r["split"] for r in external_rows))
        external_stats["by_query_type"] = dict(Counter(r["query_type"] for r in external_rows))
        if external_rows:
            write_jsonl(out_dir / "fp_eval_external.jsonl", external_rows)
        print(f"[prepare] external eval queries: {len(external_rows)} kept ({external_stats.get('dropped', 0)} dropped)")

    # Leakage checks -------------------------------------------------------
    train_queries_norm = {normalize_whitespace(r["query"]) for r in train_rows}
    train_targets = {r["target_kb_id"] for r in train_rows}
    eval_norm = {normalize_whitespace(r["query"]) for r in external_rows}
    overlap_external_train = len(eval_norm & train_queries_norm)
    leakage = {
        "train_dev_target_overlap": sorted(train_targets & dev_ids),
        "train_test_target_overlap": sorted(train_targets & test_ids),
        "dev_test_target_overlap": sorted(dev_ids & test_ids),
        "train_vs_external_query_overlap": overlap_external_train,
        "train_hard_negative_in_train_only": all(
            set(r["hard_negative_ids"]).issubset(train_ids) and r["target_kb_id"] not in r["hard_negative_ids"]
            for r in train_rows
        ),
    }
    if leakage["train_dev_target_overlap"] or leakage["train_test_target_overlap"] or leakage["dev_test_target_overlap"]:
        raise RuntimeError(f"split leakage detected: {leakage}")
    if not leakage["train_hard_negative_in_train_only"]:
        raise RuntimeError("hard negative leakage detected")

    # Integrity checks -----------------------------------------------------
    all_queries = [r["query"] for r in train_rows + dev_rows + test_rows]
    if any(not q.strip() for q in all_queries):
        raise RuntimeError("empty query generated")
    id_leak = 0
    for row in train_rows + dev_rows + test_rows:
        target = row.get("target_kb_id")
        if target and target.lower() in row["query"].lower():
            id_leak += 1
    if id_leak:
        print(f"[prepare] warning: {id_leak} queries still contain their kb id; filtering", file=sys.stderr)
        for rows in (train_rows, dev_rows, test_rows):
            for row in rows:
                target = row.get("target_kb_id")
                if target and target.lower() in row["query"].lower():
                    row["query"] = re.sub(re.escape(target), "", row["query"], flags=re.IGNORECASE).strip()

    # Write outputs --------------------------------------------------------
    n_train = write_jsonl(out_dir / "fp_train.jsonl", train_rows)
    n_dev = write_jsonl(out_dir / "fp_dev.jsonl", dev_rows)
    n_test = write_jsonl(out_dir / "fp_test.jsonl", test_rows)
    if external_stats.get("present") and not external_rows:
        # Keep a valid empty file for downstream tooling? Skip to avoid confusion.
        pass

    meta = {
        "generator_version": GENERATOR_VERSION,
        "created_at": utc_now_iso(),
        "seed": args.seed,
        "kb_path": str(kb_path),
        "kb_sha256": sha256_file(kb_path),
        "kb_entries": len(entries),
        "splits": {
            "train": sorted(train_ids),
            "dev": sorted(dev_ids),
            "test": sorted(test_ids),
        },
        "counts": {
            "train": n_train,
            "dev_positive": len(dev_positive_rows),
            "dev_negative": len(dev_rows) - len(dev_positive_rows),
            "test_positive": len(test_positive_rows),
            "test_negative": len(test_rows) - len(test_positive_rows),
            "external_eval": len(external_rows),
        },
        "query_types": {
            "train": dict(Counter(r["query_type"] for r in train_rows)),
            "dev": dict(Counter(r["query_type"] for r in dev_rows)),
            "test": dict(Counter(r["query_type"] for r in test_rows)),
        },
        "negative_types": {
            "dev": dict(Counter(r.get("negative_type") for r in dev_rows if r.get("is_negative"))),
            "test": dict(Counter(r.get("negative_type") for r in test_rows if r.get("is_negative"))),
        },
        "hard_negatives_per_train_query": args.hard_negatives,
        "hard_negative_train_queries": sum(1 for r in train_rows if r["hard_negative_ids"]),
        "external_eval": external_stats,
        "leakage_checks": leakage,
        "outputs": {
            "train": str(out_dir / "fp_train.jsonl"),
            "dev": str(out_dir / "fp_dev.jsonl"),
            "test": str(out_dir / "fp_test.jsonl"),
            "external": str(out_dir / "fp_eval_external.jsonl") if external_rows else None,
        },
    }
    write_json(out_dir / "fp_dataset_meta.json", meta)

    print(
        f"[prepare] wrote train={n_train} dev={n_dev} test={n_test} external={len(external_rows)} "
        f"-> {out_dir}"
    )
    print(f"[prepare] train query types: {meta['query_types']['train']}")
    print(f"[prepare] leakage checks: {leakage}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
