#!/usr/bin/env python3
"""Shared helpers for the Baton CTF knowledge-base pipeline.

This module is intentionally dependency-light: Python standard library plus the
already-installed PyYAML (used only if available for SKILL.md frontmatter).
It never stores or prints model API keys; see ``qwen_enrich.py`` for the Qwen
client and key loading.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

# ---------------------------------------------------------------------------
# Paths and source definitions
# ---------------------------------------------------------------------------

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CACHE_DIR = Path(
    os.environ.get(
        "BATON_KB_CACHE_DIR",
        str(Path.home() / ".cache" / "baton" / "knowledge-sources"),
    )
)
DEFAULT_WORK_DIR = Path(
    os.environ.get(
        "BATON_KB_WORK_DIR",
        str(Path.home() / ".cache" / "baton" / "knowledge-work"),
    )
)
DEFAULT_OUT_DIR = REPO_ROOT / "data" / "knowledge"

SOURCE_SPECS: dict[str, dict[str, Any]] = {
    "ctf-wiki": {
        "key": "ctf-wiki",
        "repo": "CTF-Wiki/CTF-Wiki",
        "repo_short": "ctf-wiki",
        "repo_url": "https://github.com/CTF-Wiki/CTF-Wiki",
        "clone_url": "https://github.com/CTF-Wiki/CTF-Wiki.git",
        "branch": "master",
        "dir": "ctf-wiki",
        "license": "CC-BY-NC-SA-4.0",
        "license_name": "Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International",
        "license_url": "https://creativecommons.org/licenses/by-nc-sa/4.0/",
        "content_root": "docs/zh/docs",
        "site_base": "https://ctf-wiki.org",
    },
    "ctf-skills": {
        "key": "ctf-skills",
        "repo": "ljagiello/ctf-skills",
        "repo_short": "ctf-skills",
        "repo_url": "https://github.com/ljagiello/ctf-skills",
        "clone_url": "https://github.com/ljagiello/ctf-skills.git",
        "branch": "main",
        "dir": "ctf-skills",
        "license": "MIT",
        "license_name": "MIT License",
        "license_url": "https://github.com/ljagiello/ctf-skills/blob/main/LICENSE",
        "content_root": ".",
        "site_base": "https://github.com/ljagiello/ctf-skills",
    },
}

ALLOWED_CATEGORIES = [
    "pwn",
    "web",
    "reverse",
    "crypto",
    "misc",
    "forensics",
    "osint",
    "blockchain",
    "ai-ml",
    "android",
]

# Schema v2 card fields (Trap/Playbook/technique cards).  Legacy entries are
# migrated by scripts/knowledge/migrate_kb_v2.py; new entries built by
# build_kb.py receive the same fields with defaults.
KB_SCHEMA_VERSION = 2
ALLOWED_DIFFICULTIES = ("entry", "medium", "hard")
ALLOWED_REVIEW_STATUSES = ("legacy", "draft", "reviewed")
V2_LIST_FIELDS = (
    "steps",
    "verify",
    "pitfalls",
    "negative_result_checks",
    "trap_tags",
    "evidence_wp",
)
V2_TEXT_FIELDS = ("difficulty", "review_status", "when")

CATEGORY_LABELS_ZH = {
    "pwn": "二进制利用 (Pwn)",
    "web": "Web 安全",
    "reverse": "逆向工程 (Reverse)",
    "crypto": "密码学 (Crypto)",
    "misc": "杂项 (Misc)",
    "forensics": "取证与隐写 (Forensics)",
    "osint": "开源情报 (OSINT)",
    "blockchain": "区块链与智能合约",
    "ai-ml": "AI / ML 安全",
    "android": "Android 逆向",
}


# ---------------------------------------------------------------------------
# Small utilities
# ---------------------------------------------------------------------------


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", errors="replace")).hexdigest()


def ensure_dir(path: Path) -> Path:
    path.mkdir(parents=True, exist_ok=True)
    return path


def atomic_write_text(path: Path, text: str) -> None:
    ensure_dir(path.parent)
    fd, tmp_name = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_name, path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def atomic_write_json(path: Path, obj: Any) -> None:
    atomic_write_text(path, json.dumps(obj, ensure_ascii=False, indent=2) + "\n")


def atomic_write_jsonl(path: Path, records: Iterable[dict[str, Any]]) -> None:
    lines = []
    for record in records:
        lines.append(json.dumps(record, ensure_ascii=False, separators=(",", ":")))
    atomic_write_text(path, "\n".join(lines) + ("\n" if lines else ""))


def load_json(path: Path, default: Any = None) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return default


def iter_jsonl_lenient(path: Path) -> tuple[list[dict[str, Any]], int]:
    """Read JSONL, skipping malformed lines. Returns (records, corrupt_count)."""
    records: list[dict[str, Any]] = []
    corrupt = 0
    if not path.exists():
        return records, 0
    try:
        raw = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return records, 1
    for line in raw.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except Exception:  # noqa: BLE001 - corrupted line recovery
            corrupt += 1
            continue
        if isinstance(obj, dict):
            records.append(obj)
        else:
            corrupt += 1
    return records, corrupt


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    records, corrupt = iter_jsonl_lenient(path)
    if corrupt:
        print(f"[warn] ignored {corrupt} corrupt JSONL line(s) in {path}")
    return records


# ---------------------------------------------------------------------------
# Sanitisation / secret redaction
# ---------------------------------------------------------------------------

_PRIVATE_KEY_RE = re.compile(
    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
    re.S,
)
_FLAG_PREFIXES = (
    "flag|ctf|htb|picoctf|pico|dice|hitcon|0ctf|tctf|n1ctf|qwb|moectf|nssctf|actf|buu|"
    "flare|rctf|starctf|defcon|googlectf|vsctf|sekai|lactf|idek|utflag|tjctf|uiuctf|"
    "irisctf|corctf|maple|amateursctf|seccon|asis|balsn|hxp|justctf|line|rgb|midnight|"
    "bbctf|bi0s|dasc|crewctf|b01lers|csaw|angstrom|grey|ictf|smiley|l3ak|wolvctf|swampctf|"
    "kctf|uctf|zer0pts|tjctf|pwnme|m0lecon|srdnlen|openecsc"
)
_FLAG_RE = re.compile(
    r"(?i)\b(?:" + _FLAG_PREFIXES + r")[A-Za-z0-9_-]*\{[A-Za-z0-9_!@#$%^&*+=:;,.?/\-]{1,200}\}"
)
_SECRET_PATTERNS: list[tuple[re.Pattern[str], str]] = [
    (_PRIVATE_KEY_RE, "[REDACTED_PRIVATE_KEY]"),
    (re.compile(r"\bsk-[A-Za-z0-9_-]{16,}\b"), "[REDACTED]"),
    (re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}\b"), "[REDACTED]"),
    (re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"), "[REDACTED]"),
    (re.compile(r"\bAKIA[0-9A-Z]{16}\b"), "[REDACTED]"),
    (re.compile(r"\bAIza[0-9A-Za-z_-]{20,}\b"), "[REDACTED]"),
    (re.compile(r"\btvly-[A-Za-z0-9_-]{16,}\b"), "[REDACTED]"),
    (re.compile(r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"), "[REDACTED]"),
    (re.compile(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{12,}"), "Bearer [REDACTED]"),
    (re.compile(r"(?i)(https?://[^/\s:@]+:)([^/\s@]+)(@)"), r"\1[REDACTED]\3"),
    (
        re.compile(
            r"(?i)\b(api[_-]?key|access[_-]?token|auth[_-]?token|secret[_-]?key|"
            r"client[_-]?secret|private[_-]?key|password|passwd|pwd)\b"
            r"(\s*[:=]\s*)([\"']?)([A-Za-z0-9_\-./+=]{12,})\3"
        ),
        r"\1\2\3[REDACTED]\3",
    ),
    (_FLAG_RE, "[REDACTED_FLAG]"),
]


def redact_sensitive(text: str) -> str:
    """Redact private keys, common API tokens, credentials and braced flags."""
    if not text:
        return ""
    out = text
    for pattern, replacement in _SECRET_PATTERNS:
        out = pattern.sub(replacement, out)
    return out


def clean_text(value: Any, max_len: int | None = None, single_line: bool = True) -> str:
    """Normalise a string for JSON output and redact sensitive values."""
    if value is None:
        return ""
    if not isinstance(value, str):
        value = str(value)
    value = value.replace("\ufeff", "").replace("\u200b", "").replace("\u200c", "").replace("\u200d", "")
    # Replace control chars except newline/tab.
    value = "".join(ch if (ch in "\n\t" or ord(ch) >= 32) else " " for ch in value)
    value = re.sub(r"[ \t\r\f\v]+", " ", value)
    if single_line:
        value = re.sub(r"\s+", " ", value)
    else:
        value = re.sub(r"\n{3,}", "\n\n", value)
    value = redact_sensitive(value).strip()
    if max_len and len(value) > max_len:
        value = value[: max(1, max_len - 1)].rstrip() + "…"
    return value


def clean_list(
    values: Any,
    *,
    max_items: int = 20,
    max_len: int = 120,
    min_len: int = 1,
    split_strings: bool = False,
) -> list[str]:
    """Clean, redact and case-insensitively de-duplicate a list of strings."""
    if values is None:
        return []
    if isinstance(values, str):
        if split_strings:
            values = re.split(r"[,，;；\n]+", values)
        else:
            values = [values]
    if not isinstance(values, (list, tuple, set)):
        values = [values]
    out: list[str] = []
    seen: set[str] = set()
    for item in values:
        if isinstance(item, (dict, list)):
            continue
        text = clean_text(item, max_len=max_len)
        if len(text) < min_len:
            continue
        key = text.casefold()
        if key in seen:
            continue
        seen.add(key)
        out.append(text)
        if len(out) >= max_items:
            break
    return out


def dedup_preserve(values: Iterable[str], key=lambda s: s.casefold()) -> list[str]:
    out: list[str] = []
    seen: set[str] = set()
    for item in values:
        if not item:
            continue
        k = key(item)
        if k in seen:
            continue
        seen.add(k)
        out.append(item)
    return out


# ---------------------------------------------------------------------------
# Frontmatter and Markdown parsing
# ---------------------------------------------------------------------------


def _fm_scalar(fm: dict[str, Any], key: str, max_len: int = 600) -> str:
    val = fm.get(key)
    if isinstance(val, (str, int, float)):
        return clean_text(str(val), max_len=max_len)
    return ""


def parse_frontmatter(text: str) -> tuple[dict[str, Any], str]:
    if text.startswith("\ufeff"):
        text = text.lstrip("\ufeff")
    if not text.startswith("---"):
        return {}, text
    lines = text.splitlines(keepends=True)
    if not lines or lines[0].strip() != "---":
        return {}, text
    end = None
    for i in range(1, min(len(lines), 200)):
        if lines[i].strip() in ("---", "..."):
            end = i
            break
    if end is None:
        return {}, text
    raw = "".join(lines[1:end])
    body = "".join(lines[end + 1 :])
    fm: dict[str, Any] = {}
    if len(raw) <= 20000:
        try:
            import yaml  # type: ignore

            loaded = yaml.safe_load(raw)
            if isinstance(loaded, dict):
                fm = {str(k): v for k, v in loaded.items()}
        except Exception:  # noqa: BLE001 - malformed frontmatter is untrusted
            for line in raw.splitlines():
                m = re.match(r"^([A-Za-z0-9_-]+):\s*(.*)$", line)
                if m:
                    fm[m.group(1)] = m.group(2).strip().strip("\"'")
    return fm, body


_FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})\s*([^\s`]*)?.*$")
_HEADING_RE = re.compile(r"^(#{1,6})\s+(.+?)\s*#*\s*$")
_HTML_COMMENT_RE = re.compile(r"<!--.*?-->", re.S)
_IMAGE_RE = re.compile(r"!\[([^\]]*)\]\([^)]*\)")
_MD_LINK_RE = re.compile(r"\[([^\]]+)\]\(([^)\s]+)[^)]*\)")
_BARE_URL_RE = re.compile(r"https?://[^\s<>\"'）)\]，。；、]+")
_HTML_TAG_RE = re.compile(r"</?[A-Za-z][^>]*>")
_TOC_LINE_RE = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s*\[[^\]]+\]\(#")
_ADMONITION_RE = re.compile(r"^\s*(?:!!!|\?\?\?)\s+\w+")
_ANCHOR_LINK_RE = re.compile(r"\[[^\]]*\]\(#\)")
_HORIZONTAL_RE = re.compile(r"^\s*(?:-{3,}|\*{3,}|_{3,})\s*$")
_TABLE_SEP_RE = re.compile(r"^\s*\|?[\s:|-]+\|[\s:|-]*$")


def _is_cjk(ch: str) -> bool:
    code = ord(ch)
    return (
        0x4E00 <= code <= 0x9FFF
        or 0x3400 <= code <= 0x4DBF
        or 0xF900 <= code <= 0xFAFF
    )


def count_cjk(text: str) -> int:
    return sum(1 for ch in text if _is_cjk(ch))


def detect_language(text: str, default: str = "en") -> str:
    cjk = count_cjk(text)
    latin_letters = sum(1 for ch in text if ("a" <= ch.lower() <= "z"))
    if cjk >= 30 and cjk >= 0.06 * max(1, cjk + latin_letters):
        return "zh"
    if default == "zh" and cjk >= 10:
        return "zh"
    return "en"


def _strip_markdown_inline(raw: str) -> str:
    s = raw
    s = _HTML_COMMENT_RE.sub("", s)
    s = _IMAGE_RE.sub("", s)
    s = _MD_LINK_RE.sub(lambda m: m.group(1), s)
    s = _ANCHOR_LINK_RE.sub("", s)
    s = _BARE_URL_RE.sub("", s)
    s = _HTML_TAG_RE.sub("", s)
    s = s.replace("**", "").replace("__", "").replace("~~", "")
    s = s.replace("`", "")
    s = re.sub(r"(?<!\w)\*([^*\n]+)\*(?!\w)", r"\1", s)
    s = re.sub(r"(?<!\w)_([^_\n]+)_(?!\w)", r"\1", s)
    return s


def _join_prose_lines(lines: list[str]) -> str:
    out = ""
    for line in lines:
        piece = line.strip()
        if not piece:
            continue
        if not out:
            out = piece
        elif _is_cjk(out[-1]) or _is_cjk(piece[0]):
            out += piece
        else:
            out += " " + piece
    return out


def _clean_heading(text: str) -> str:
    s = _strip_markdown_inline(text)
    s = re.sub(r"^\s*(?:\d+(?:\.\d+)*)[.)、]?\s*", "", s)
    s = re.sub(r"\s+", " ", s).strip()
    return clean_text(s, max_len=120)


_ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_TOOL_RE = re.compile(
    r"^\s*(?:sudo\s+)?(?:env\s+\S+=\S+\s+)?(?:"
    r"pip3?|apt(?:-get)?|yum|dnf|brew|gem|npm|npx|cargo|go|uv|python3?|gdb|pwndbg|gef|"
    r"objdump|readelf|nm|strings|file|xxd|hexdump|binwalk|foremost|exiftool|steghide|"
    r"zsteg|stegsolve|volatility3?|vol\.py|tshark|tcpdump|wireshark|sqlmap|ffuf|gobuster|"
    r"dirsearch|curl|wget|nc|ncat|socat|ssh|scp|git|docker|qemu-[a-z0-9-]+|checksec|"
    r"ROPgadget|ropper|one_gadget|seccomp-tools|r2|radare2|rizin|ghidra|frida|apktool|"
    r"jadx|java|perl|ruby|node|php|z3|sage|gp|strace|ltrace|patchelf|upx|unzip|tar|7z|"
    r"rar|mkfifo|cat|echo|chmod|base64|openssl|yara|capstone|unicorn|angr|make|cmake|"
    r"gcc|clang|lldb|ida|windbg|dnspy|ilspy|de4dot|dotnet|mono|wsjtx|gnuradio|rfcat|"
    r"sed|awk|grep|find|xargs"
    r")\b",
    re.I,
)
_SEED_RE = re.compile(r"^\s*([A-Za-z_][A-Za-z0-9_.-]*)\s+seed\b")


def _extract_shell_commands(code_blocks: list[dict[str, str]]) -> list[str]:
    shell_langs = {
        "bash",
        "sh",
        "shell",
        "zsh",
        "console",
        "shellsession",
        "cmd",
        "powershell",
        "ps1",
        "bat",
    }
    out: list[str] = []
    for block in code_blocks:
        lang = (block.get("lang") or "").strip().lower()
        code = _ANSI_RE.sub("", block.get("code") or "")
        is_shell = lang in shell_langs
        count = 0
        for raw_line in code.splitlines():
            stripped = raw_line.strip()
            if not stripped:
                continue
            if stripped.startswith("```") or stripped.startswith("~~~"):
                continue
            if stripped.startswith("//") or stripped.startswith("/*") or stripped.startswith("*"):
                continue
            if stripped.startswith("$") or stripped.startswith(">"):
                # Prompt-prefixed commands are unambiguous.
                cmd = re.sub(r"^[$>]+\s*", "", stripped).strip()
            elif re.match(r"^➜\s+\S+\s+", stripped):
                cmd = re.sub(r"^➜\s+\S+\s+", "", stripped).strip()
            elif re.match(r"^[A-Za-z0-9_.-]+@[A-Za-z0-9_.-]+:[^$#]*[$#]\s+", stripped):
                cmd = re.sub(r"^[A-Za-z0-9_.-]+@[A-Za-z0-9_.-]+:[^$#]*[$#]\s+", "", stripped).strip()
            elif stripped.startswith("#") and not stripped.startswith("#!"):
                candidate = stripped.lstrip("#").strip()
                if not _TOOL_RE.match(candidate):
                    continue
                cmd = candidate
            elif is_shell:
                if stripped.startswith("#!"):
                    continue
                # Drop compiler/runtime diagnostics and source code lines that
                # frequently appear in shell output examples.
                if re.search(r"(?:^|\s)\S+\.\w+:\d+(?::\d+)?:", stripped):
                    continue
                if re.match(r"^(?:warning|error|In function|note:)\b", stripped, re.I):
                    continue
                if stripped.endswith("\\"):
                    stripped = stripped[:-1].rstrip()
                if len(stripped) < 2 or len(stripped) > 220:
                    continue
                if re.match(r"^(?:#|//|--|usage:|Usage:|example:|Example:)", stripped):
                    continue
                if not _TOOL_RE.match(stripped):
                    continue
                cmd = stripped
            else:
                if not (_SEED_RE.match(stripped) or _TOOL_RE.match(stripped)):
                    continue
                cmd = stripped
            cmd = _ANSI_RE.sub("", cmd)
            cmd = re.sub(r"\s+", " ", cmd).strip()
            # Strip inline shell comments only when preceded by whitespace + #.
            cmd = re.sub(r"\s+#\s.*$", "", cmd).strip()
            cmd = clean_text(cmd, max_len=240)
            if not cmd or len(cmd) < 2:
                continue
            if cmd.endswith((":", "：")):
                continue
            if cmd in out:
                continue
            out.append(cmd)
            count += 1
            if count >= 5:
                break
        if len(out) >= 14:
            break
    return out[:14]


def parse_markdown_document(text: str, fallback_title: str = "", path_hint: str = "") -> dict[str, Any]:
    fm, body = parse_frontmatter(text)
    body = body.replace("\ufeff", "")
    lines = body.splitlines()

    headings: list[dict[str, Any]] = []
    paragraphs: list[str] = []
    code_blocks: list[dict[str, str]] = []
    links: list[dict[str, str]] = []

    # Collect markdown links from raw body before cleaning.
    seen_urls: set[str] = set()
    for m in re.finditer(r"(?<!!)\[([^\]]*)\]\((https?://[^\s)]+)\)", body):
        url = m.group(2).rstrip(".,;")
        if any(x in url.lower() for x in ("img.shields.io", "badge", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg")):
            continue
        if url in seen_urls:
            continue
        seen_urls.add(url)
        title = clean_text(m.group(1) or url, max_len=120)
        links.append({"title": title, "url": url})
        if len(links) >= 25:
            break
    for m in re.finditer(r"(?<![(\"'])(https?://[^\s<>\"'）)\]，。；、]+)", body):
        url = m.group(1).rstrip(".,;")
        if url in seen_urls:
            continue
        if any(x in url.lower() for x in ("img.shields.io", "badge", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg")):
            continue
        seen_urls.add(url)
        links.append({"title": url, "url": url})
        if len(links) >= 25:
            break

    in_code = False
    fence_char = ""
    fence_len = 0
    code_lang = ""
    code_buf: list[str] = []
    prose_buf: list[str] = []
    code_line_count = 0

    def flush_prose() -> None:
        nonlocal prose_buf
        if not prose_buf:
            return
        raw_block = "\n".join(prose_buf)
        prose_buf = []
        if _TOC_LINE_RE.match(raw_block.strip()):
            return
        raw_lines = [ln for ln in raw_block.splitlines() if ln.strip()]
        if raw_lines:
            table_like = sum(
                1
                for ln in raw_lines
                if ln.strip().startswith("|") or ln.count("|") >= 2
            )
            if table_like >= max(1, int(len(raw_lines) * 0.6)):
                # Prefer prose for excerpts/summaries; full tables remain available
                # to the model via section-aware digests.
                return
        # Drop TOC/anchor-link only blocks.
        if "](#" in raw_block:
            kept = []
            for ln in raw_block.splitlines():
                if _TOC_LINE_RE.match(ln) or _ANCHOR_LINK_RE.search(ln):
                    continue
                kept.append(ln)
            raw_block = "\n".join(kept)
        # Drop pure table separator blocks.
        if not raw_block.strip() or _TABLE_SEP_RE.match(raw_block.strip()):
            return
        cleaned_lines: list[str] = []
        for ln in raw_block.splitlines():
            s = ln.strip()
            if not s:
                continue
            if _ADMONITION_RE.match(s) or _HORIZONTAL_RE.match(s):
                continue
            if s.startswith("|") and s.count("|") >= 4:
                # Avoid feeding large markdown tables into excerpts; keep short rows.
                if len(s) > 160:
                    continue
            if _IMAGE_RE.fullmatch(s) or _ANCHOR_LINK_RE.fullmatch(s):
                continue
            clean_ln = _strip_markdown_inline(s)
            clean_ln = re.sub(r"^\s*(?:[-*+]|\d+[.)])\s+", "", clean_ln)
            clean_ln = re.sub(r"^\s*>\s?", "", clean_ln)
            clean_ln = re.sub(r"^\s*\[[ xX]\]\s*", "", clean_ln)
            clean_ln = clean_ln.strip()
            if not clean_ln:
                continue
            if re.fullmatch(r"[|:;\-—=\s]+", clean_ln):
                continue
            cleaned_lines.append(clean_ln)
        joined = _join_prose_lines(cleaned_lines)
        joined = clean_text(joined, max_len=None)
        if len(joined) >= 4:
            paragraphs.append(joined)

    for line in lines:
        fence_match = _FENCE_RE.match(line)
        if fence_match:
            marker = fence_match.group(1)
            if not in_code:
                flush_prose()
                in_code = True
                fence_char = marker[0]
                fence_len = len(marker)
                code_lang = (fence_match.group(2) or "").strip().lower()
                code_buf = []
                code_line_count = 0
                continue
            if (
                in_code
                and marker[0] == fence_char
                and len(marker) >= fence_len
                and line.strip().strip(fence_char) == ""
            ):
                code_text = "\n".join(code_buf)
                if len(code_text) > 12000:
                    code_text = code_text[:12000] + "\n[truncated]"
                code_blocks.append({"lang": code_lang, "code": code_text})
                in_code = False
                code_buf = []
                code_lang = ""
                continue
        if in_code:
            if code_line_count < 500:
                code_buf.append(line)
                code_line_count += 1
            continue

        heading_match = _HEADING_RE.match(line)
        if heading_match:
            flush_prose()
            level = len(heading_match.group(1))
            htext = _clean_heading(heading_match.group(2))
            low = htext.casefold()
            if htext and low not in ("table of contents", "contents", "目录", "toc"):
                headings.append({"level": level, "text": htext})
            continue
        if not line.strip() or _HORIZONTAL_RE.match(line):
            flush_prose()
            continue
        prose_buf.append(line)

    if in_code and code_buf:
        code_blocks.append({"lang": code_lang, "code": "\n".join(code_buf)[:12000]})
    flush_prose()

    title = ""
    for h in headings:
        if h["level"] == 1:
            title = h["text"]
            break
    if not title and headings:
        title = headings[0]["text"]
    fallback = clean_text(fallback_title, max_len=120)
    title = derive_title(title, fm, fallback, path_hint)
    headings_text = " ".join(h["text"] for h in headings)
    prose_sample = " ".join(paragraphs[:4])
    language = detect_language(prose_sample + " " + headings_text, default="zh" if path_hint.startswith("docs/zh/") else "en")
    commands = _extract_shell_commands(code_blocks)
    excerpt, highlights = make_excerpt_and_highlights(paragraphs, headings, fallback_title=title, fm=fm)
    summary = make_script_summary(paragraphs, headings, title=title, fm=fm, repo_path=path_hint)

    return {
        "frontmatter": fm,
        "title": title,
        "headings": [h["text"] for h in headings[:60]],
        "heading_records": headings[:80],
        "paragraphs": paragraphs,
        "code_blocks": code_blocks[:40],
        "commands": commands,
        "links": links,
        "excerpt": excerpt,
        "highlights_script": highlights,
        "summary_script": summary,
        "language": language,
        "body_text": body,
        "prose_chars": sum(len(p) for p in paragraphs),
        "code_chars": sum(len(b["code"]) for b in code_blocks),
    }


_GENERIC_TITLES = {
    "introduction",
    "intro",
    "overview",
    "readme",
    "summary",
    "preface",
    "contents",
    "table of contents",
    "简介",
    "介绍",
    "概述",
    "目录",
    "前言",
    "总结",
}


def _humanize_slug(slug: str) -> str:
    s = re.sub(r"[-_]+", " ", slug).strip()
    s = re.sub(r"\s+", " ", s)
    if not s:
        return ""
    # Common acronym normalisation for derived titles.
    s = re.sub(r"\bctf\b", "CTF", s, flags=re.I)
    s = re.sub(r"\bida\b", "IDA", s, flags=re.I)
    if s[0].isalpha() and s[0].isascii():
        s = s[0].upper() + s[1:]
    return s


def derive_title(h1: str, fm: dict[str, Any], fallback: str, path_hint: str) -> str:
    h1 = clean_text(h1, max_len=120)
    if h1 and h1.casefold() not in _GENERIC_TITLES:
        return h1
    fm_title = _fm_scalar(fm, "title", 100) or _fm_scalar(fm, "name", 100)
    if fm_title:
        return fm_title
    parts = [p for p in re.split(r"[\\/]", path_hint) if p]
    # Remove common prefixes and extensions.
    if parts and parts[-1].lower().endswith(".md"):
        parts[-1] = parts[-1][:-3]
    drop = {"docs", "zh", "zh-tw", "en", "docs", "md", "index", "readme", "skill", "introduction", "intro"}
    useful = [p for p in parts if p.lower() not in drop]
    fallback_clean = clean_text(fallback, max_len=80)
    if "/" in fallback_clean or "\\" in fallback_clean:
        fallback_clean = ""
    if useful and fallback_clean:
        tail = " / ".join(_humanize_slug(p) for p in useful[-2:])
        return clean_text(f"{tail} — {fallback_clean}", max_len=120)
    if useful:
        return clean_text(" / ".join(_humanize_slug(p) for p in useful[-2:]), max_len=120)
    return clean_text(h1 or fallback_clean or "Untitled", max_len=120) or "Untitled"


_PLACEHOLDER_RE = re.compile(
    r"待补充|待施工|施工中|待完善|未完待续|to be continued|under construction|\bTODO\b|\bTBD\b",
    re.I,
)


def _is_low_value_paragraph(p: str) -> bool:
    if not p or len(p) < 6:
        return True
    if _PLACEHOLDER_RE.search(p) and len(p) < 120:
        return True
    if "](#" in p:
        return True
    return False


def _split_sentences(text: str) -> list[str]:
    # Split on Chinese/English sentence punctuation while keeping reasonable units.
    parts = re.split(r"(?<=[。！？!?；;])\s*|(?<=[.])\s+(?=[A-Z0-9\u4e00-\u9fff])", text)
    return [clean_text(p, max_len=None) for p in parts if p and len(clean_text(p)) >= 8]


def _is_nav_or_flag_block(p: str) -> bool:
    if not p:
        return True
    if "Back to" in p and ("Index" in p or "Challenge" in p):
        return True
    if p.startswith(("←", "→")):
        return True
    if "[REDACTED_FLAG]" in p and len(p) < 200:
        return True
    if re.match(r"^(?:nc|ncat|socat)\s+\S+\s+\d+", p) and len(p) < 180:
        return True
    return False


def make_excerpt_and_highlights(
    paragraphs: list[str],
    headings: list[dict[str, Any]],
    *,
    fallback_title: str,
    fm: dict[str, Any],
    max_excerpt: int = 420,
) -> tuple[str, list[str]]:
    fm_desc = _fm_scalar(fm, "description", max_excerpt * 2)
    candidates = [
        p for p in paragraphs if not _is_low_value_paragraph(p) and not _is_nav_or_flag_block(p)
    ]
    if not candidates:
        candidates = [p for p in paragraphs if p and len(p) >= 4 and not _is_nav_or_flag_block(p)]
    narrative: list[str] = []
    if fm_desc and len(fm_desc) >= 20:
        narrative.append(fm_desc)
    narrative.extend(candidates)

    excerpt = ""
    if narrative:
        first = narrative[0]
        excerpt = first
        if len(excerpt) < 140 and len(narrative) > 1:
            excerpt = excerpt.rstrip("。.!！?？;；") + "；" + narrative[1]
        excerpt = clean_text(excerpt, max_len=max_excerpt)

    if not excerpt:
        if headings:
            excerpt = clean_text("涉及：" + "、".join(h["text"] for h in headings[:6]), max_len=max_excerpt)
        else:
            excerpt = clean_text(fallback_title, max_len=max_excerpt) or "（无可用摘录）"

    highlights: list[str] = []
    for p in narrative[:3]:
        for sent in _split_sentences(p):
            sent = clean_text(sent, max_len=180)
            if sent and sent not in highlights and not _is_nav_or_flag_block(sent):
                highlights.append(sent)
            if len(highlights) >= 3:
                break
        if len(highlights) >= 3:
            break
    if not highlights:
        highlights = [excerpt[:160]]
    return excerpt, highlights


def make_script_summary(
    paragraphs: list[str],
    headings: list[dict[str, Any]],
    *,
    title: str,
    fm: dict[str, Any],
    repo_path: str,
) -> str:
    fm_desc = _fm_scalar(fm, "description", 280)
    candidates = [
        p for p in paragraphs if not _is_low_value_paragraph(p) and not _is_nav_or_flag_block(p)
    ]
    summary = ""
    if fm_desc and len(fm_desc) >= 20:
        summary = fm_desc
    if not summary and candidates:
        summary = candidates[0]
        if len(summary) < 60 and len(candidates) > 1:
            summary = summary + " " + candidates[1]
        summary = clean_text(summary, max_len=280)
    if not summary:
        hs = [h["text"] for h in headings[:5]]
        if hs:
            summary = clean_text("涉及 " + "、".join(hs), max_len=280)
    if not summary:
        summary = clean_text(f"{title}（{repo_path}）", max_len=280)
    return summary or title


# ---------------------------------------------------------------------------
# Scripts (.py/.sh) extraction
# ---------------------------------------------------------------------------


def parse_script_document(text: str, path: str) -> dict[str, Any]:
    text = text.replace("\ufeff", "")
    summary = ""
    function_names: list[str] = []
    header_comments: list[str] = []

    if path.endswith(".py"):
        try:
            import ast

            tree = ast.parse(text)
            doc = ast.get_docstring(tree) or ""
            if doc:
                first_para = doc.strip().split("\n\n")[0]
                summary = clean_text(first_para, max_len=280)
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                    if node.name and not node.name.startswith("_"):
                        function_names.append(node.name)
        except Exception:  # noqa: BLE001 - untrusted script text
            pass
    # Header comments (top 80 lines).
    skip_comment_re = re.compile(
        r"^(?:shellcheck|audit-ok|set\s+-|set\s+-o|shopt\s|SPDX-|Copyright\b|Licen[cs]e\b|vim:|-\*-)",
        re.I,
    )
    for line in text.splitlines()[:80]:
        s = line.strip()
        if s.startswith("#!") or s.startswith("# -*-"):
            continue
        if s.startswith("#"):
            c = s.lstrip("#").strip()
            c = re.sub(r"^<!--.*?-->\s*", "", c)
            # Strip trailing inline commentary like "shellcheck disable=... # reason".
            if c.lower().startswith("shellcheck ") and " # " in c:
                c = c.split(" # ", 1)[0].strip()
            if not c or skip_comment_re.match(c):
                continue
            header_comments.append(clean_text(c, max_len=200))
    if not summary and header_comments:
        summary = clean_text(" ".join(header_comments[:3]), max_len=280)
    if not summary:
        summary = ""

    # Extract important invocation / install lines.
    commands: list[str] = []
    cmd_re = re.compile(
        r"^\s*(?:\$\s+)?(?:sudo\s+)?(?:pip3?|apt(?:-get)?|brew|gem|npm|cargo|git clone|python3?|bash|sh|curl|wget|chmod|ln -s|docker|make|gcc|go install)\b.*$",
        re.M,
    )
    scored_cmds: list[tuple[int, str]] = []
    for m in cmd_re.finditer(text):
        raw_cmd = m.group(0).strip()
        if any(x in raw_cmd for x in ("$1", "$@", "${")) and "install" not in raw_cmd:
            continue
        if any(x in raw_cmd for x in (";;", "maybe_skip_backend", "print_summary", "install_apt", "install_brew", "install_python")):
            continue
        line = clean_text(raw_cmd, max_len=220)
        if not line:
            continue
        priority = 0
        if re.search(r"\b(?:pip3?|apt(?:-get)?|brew|gem|npm|cargo|git clone|go install)\b", line):
            priority += 2
        if line.startswith(("python", "./")):
            priority -= 1
        scored_cmds.append((priority, line))
    scored_cmds.sort(key=lambda item: (-item[0], len(item[1])))
    for _, line in scored_cmds:
        if line not in commands:
            commands.append(line)
        if len(commands) >= 10:
            break
    # Usage lines from docstrings/comments.
    for line in text.splitlines()[:140]:
        s = line.strip().lstrip("#").strip()
        if re.match(r"^(?:python3?|\./)\s+\S+", s):
            c = clean_text(s, max_len=220)
            if c and c not in commands:
                commands.append(c)
        if len(commands) >= 12:
            break
    commands = commands[:12]

    links: list[dict[str, str]] = []
    seen: set[str] = set()
    for m in re.finditer(r"https?://[^\s<>\"'`）)\]]+", text):
        url = m.group(0).rstrip(".,;")
        if url in seen or any(x in url.lower() for x in (".png", ".jpg", ".svg", "badge")):
            continue
        seen.add(url)
        links.append({"title": url, "url": url})
        if len(links) >= 12:
            break

    stem_title = _humanize_slug(Path(path).stem)
    title_hint = stem_title
    if path.endswith(".py") and summary:
        short = re.split(r"[:：.\n]", summary)[0].strip()
        if 4 <= len(short) <= 60 and not short.lower().startswith(("usage", "this script", "a script", "script to")):
            title_hint = short
    title_hint = clean_text(title_hint, max_len=100) or stem_title
    excerpt = clean_text(summary or " ".join(header_comments[:2]) or title_hint, max_len=420)
    highlights = []
    for c in header_comments[:4]:
        c = clean_text(c, max_len=160)
        if c and c not in highlights:
            highlights.append(c)
        if len(highlights) >= 3:
            break
    if not highlights:
        highlights = [excerpt[:160]]
    language = detect_language(summary + " " + " ".join(header_comments[:3]), default="en")
    return {
        "frontmatter": {},
        "title": title_hint,
        "headings": function_names[:30],
        "heading_records": [{"level": 2, "text": n} for n in function_names[:30]],
        "paragraphs": [p for p in header_comments[:6]],
        "code_blocks": [],
        "commands": commands,
        "links": links,
        "excerpt": excerpt,
        "highlights_script": highlights,
        "summary_script": clean_text(summary or excerpt, max_len=280),
        "language": language,
        "body_text": text,
        "prose_chars": sum(len(c) for c in header_comments),
        "code_chars": len(text),
        "function_names": function_names,
    }


# ---------------------------------------------------------------------------
# Categories, URLs and sources
# ---------------------------------------------------------------------------


def path_category(repo_key: str, source_path: str) -> str:
    p = source_path.replace("\\", "/")
    if repo_key == "ctf-wiki":
        prefix = "docs/zh/docs/"
        rel = p[len(prefix) :] if p.startswith(prefix) else p
        parts = rel.split("/")
        top = parts[0] if parts else ""
        if top == "pwn":
            return "pwn"
        if top == "web":
            return "web"
        if top in ("reverse", "executable", "assembly"):
            return "reverse"
        if top == "crypto":
            return "crypto"
        if top == "ai":
            return "ai-ml"
        if top == "blockchain":
            return "blockchain"
        if top == "android":
            return "android"
        if top == "ics":
            return "misc"
        if top == "introduction":
            return "misc"
        if top == "misc":
            sub = parts[1] if len(parts) > 1 else ""
            if sub in ("audio", "disk-memory", "picture", "traffic"):
                return "forensics"
            if sub == "recon":
                return "osint"
            return "misc"
        return "misc"

    # ctf-skills
    if p.startswith("ctf-pwn/"):
        return "pwn"
    if p.startswith("ctf-web/"):
        if p == "ctf-web/web3.md":
            return "blockchain"
        return "web"
    if p.startswith("ctf-reverse/"):
        return "reverse"
    if p.startswith("ctf-crypto/"):
        return "crypto"
    if p.startswith("ctf-forensics/") or p.startswith("ctf-malware/"):
        return "forensics"
    if p.startswith("ctf-misc/"):
        return "misc"
    if p.startswith("ctf-osint/"):
        return "osint"
    if p.startswith("ctf-ai-ml/"):
        return "ai-ml"
    if p.startswith("ctf-similar-search/") or p.startswith("ctf-writeup/"):
        return "misc"
    if p.startswith("solve-challenge/"):
        return "misc"
    if p == "scripts/verify_crypto_examples.py":
        return "crypto"
    return "misc"


def normalize_category(raw: Any, default: str) -> str:
    if not isinstance(raw, str):
        return default
    s = raw.strip().lower()
    if not s:
        return default
    direct = {
        "pwn": "pwn",
        "web": "web",
        "reverse": "reverse",
        "crypto": "crypto",
        "misc": "misc",
        "forensics": "forensics",
        "osint": "osint",
        "blockchain": "blockchain",
        "ai-ml": "ai-ml",
        "ai/ml": "ai-ml",
        "ai_ml": "ai-ml",
        "ai ml": "ai-ml",
        "ai": "ai-ml",
        "ml": "ai-ml",
        "android": "android",
        "mobile": "android",
        "web3": "blockchain",
        "smart-contract": "blockchain",
    }
    if s in direct:
        return direct[s]
    checks: list[tuple[tuple[str, ...], str]] = [
        (("android", "apk", "smali"), "android"),
        (("blockchain", "web3", "solidity", "ethereum", "smart contract"), "blockchain"),
        (("ai-ml", "ai/ml", "llm", "machine learning", "deep learning", "artificial intelligence"), "ai-ml"),
        (("osint", "open source intelligence", "geolocation", "recon"), "osint"),
        (("forensic", "stego", "malware", "memory dump", "disk image", "pcap", "traffic analysis"), "forensics"),
        (("crypto", "cipher", "rsa", "cryptography"), "crypto"),
        (("reverse", "reversing", "disassembl", "decompil"), "reverse"),
        (("pwn", "exploit", "heap", "rop", "buffer overflow"), "pwn"),
        (("web", "sql", "xss", "ssrf", "csrf", "http"), "web"),
        (("misc", "miscellaneous"), "misc"),
    ]
    for needles, cat in checks:
        if any(n in s for n in needles):
            return cat
    return default


def resolve_category(default: str, model_raw: Any) -> str:
    """Accept model classification when valid.

    Strong path categories (pwn/web/crypto/reverse/blockchain/osint/ai-ml/android)
    stay authoritative unless the model agrees; generic path categories
    (misc/forensics) may be refined by the model.
    """
    normalized = normalize_category(model_raw, default)
    if normalized == default:
        return default
    if default in ("misc", "forensics") and normalized in ALLOWED_CATEGORIES:
        return normalized
    return default


def ctfwiki_site_url(source_path: str) -> str:
    p = source_path.replace("\\", "/")
    prefix = "docs/zh/docs/"
    if p.startswith(prefix):
        p = p[len(prefix) :]
    if p.endswith(".md"):
        p = p[:-3]
    p = p.strip("/")
    if p.endswith("/index") or p == "index":
        p = p[: -len("index")].strip("/")
    return f"https://ctf-wiki.org/{p}/" if p else "https://ctf-wiki.org/"


def github_blob_url(repo: str, ref: str, path: str) -> str:
    return f"https://github.com/{repo}/blob/{ref}/{path.lstrip('/')}"


def make_sources(repo_key: str, source_path: str, commit: str, links: list[dict[str, str]] | None = None) -> tuple[str, list[dict[str, str]]]:
    spec = SOURCE_SPECS[repo_key]
    sources: list[dict[str, str]] = []
    if repo_key == "ctf-wiki":
        main_url = ctfwiki_site_url(source_path)
        sources.append({"title": "CTF-Wiki 中文文档", "url": main_url})
        sources.append({"title": "GitHub 源文件", "url": github_blob_url(spec["repo"], commit, source_path)})
        sources.append({"title": "CTF-Wiki 仓库", "url": spec["repo_url"]})
    else:
        main_url = github_blob_url(spec["repo"], spec["branch"], source_path)
        sources.append({"title": "ctf-skills 源文件", "url": main_url})
        sources.append({"title": "ctf-skills 锁定版本源文件", "url": github_blob_url(spec["repo"], commit, source_path)})
        sources.append({"title": "ctf-skills 仓库", "url": spec["repo_url"]})
    if links:
        for item in links[:4]:
            url = (item.get("url") or "").strip()
            if not url.lower().startswith(("http://", "https://")):
                continue
            title = clean_text(item.get("title") or url, max_len=120) or url
            sources.append({"title": f"参考链接：{title}", "url": url})
    # Deduplicate by URL, preserve order.
    deduped: list[dict[str, str]] = []
    seen: set[str] = set()
    for item in sources:
        url = item["url"]
        if url in seen:
            continue
        seen.add(url)
        deduped.append(item)
    return main_url, deduped


# ---------------------------------------------------------------------------
# Programmatic keyword / tag / fingerprint fields
# ---------------------------------------------------------------------------

_STOPWORDS = {
    "the", "and", "for", "with", "that", "this", "from", "into", "using", "used", "use",
    "when", "where", "which", "what", "who", "why", "how", "are", "is", "was", "were",
    "be", "been", "being", "can", "could", "should", "would", "will", "shall", "may",
    "might", "must", "not", "but", "you", "your", "yours", "our", "ours", "their",
    "them", "they", "its", "it", "his", "her", "hers", "have", "has", "had", "does",
    "did", "doing", "done", "more", "most", "less", "least", "also", "only", "just",
    "than", "then", "there", "here", "all", "any", "some", "each", "every", "other",
    "another", "such", "per", "via", "etc", "eg", "ie", "example", "examples", "e.g",
    "i.e", "like", "see", "note", "notes", "tip", "tips", "step", "steps", "case",
    "cases", "way", "ways", "one", "two", "three", "first", "second", "next", "last",
    "new", "old", "good", "best", "common", "simple", "quick", "reference", "references",
    "overview", "introduction", "introductions", "table", "contents", "readme", "skill",
    "skills", "ctf", "ctfs", "wiki", "challenge", "challenges", "problem", "problems",
    "file", "files", "data", "text", "txt", "http", "https", "github", "github.com",
    "www", "com", "org", "net", "html", "markdown", "md", "py", "python", "script",
    "scripts", "code", "command", "commands", "tool", "tools", "usage", "install",
    "installation", "prerequisites", "related", "resources", "resource", "field", "attack",
    "attacks", "technique", "techniques", "vulnerability", "vulnerabilities", "exploit",
    "exploitation", "security", "analysis", "test", "tests", "to", "of", "in", "on", "at",
    "by", "as", "an", "or", "if", "so", "up", "out", "no", "yes", "do", "does", "make",
    "makes", "made", "get", "set", "need", "needs", "must", "given", "specified", "based",
    "known", "value", "values", "length", "size", "type", "types", "line", "lines", "input",
    "output", "result", "results", "function", "functions", "memory", "program", "process",
    "system", "server", "client", "user", "users", "request", "response", "string", "strings",
    "byte", "bytes", "bit", "bits", "flag", "flags", "short", "address", "addresses", "binary",
    "classic", "modern", "basic", "advanced", "brief", "detail", "details", "summary",
    "contents", "category", "categories", "welcome", "hello", "world", "true", "false",
    "null", "none", "error", "errors", "warn", "warning", "note", "notes", "check", "checks",
    "canonical", "directory", "cause", "causes", "chains", "defects", "observed", "protections",
    "root", "tags", "triggers", "clues", "concrete", "arch", "points", "triage", "trivial",
    "smooth", "generator", "generators", "pivot", "start", "red", "additional", "source",
    "quick", "essential", "key", "how-to", "guide", "guides", "list", "lists", "overview",
    "introduction", "introductions", "contents", "examples", "related", "resource", "docs",
    "doc", "document", "documentation", "website", "page", "pages", "section", "sections",
    "chapter", "chapters", "part", "parts", "work", "works", "working", "works", "usage",
    "supported", "support", "requires", "required", "available", "default", "defaults",
    "output", "outputs", "returns", "return", "called", "call", "calls", "contains", "contain",
    "including", "include", "includes", "depending", "depends", "different", "specific",
    "typically", "usually", "often", "always", "never", "sometimes", "instead", "without",
    "within", "between", "during", "before", "after", "under", "over", "above", "below",
    "same", "similar", "various", "several", "many", "much", "own", "self", "itself",
    "mode", "public", "placed", "accepts", "multiple", "diagnostic", "environment",
    "keywords", "overview", "analysis", "disassembly", "challenge", "bonus", "architecture",
    "platform", "info", "information", "intro", "back", "index", "read", "write",
    "main", "v1", "v2", "primary", "arbitrary", "execution", "rules", "filter", "pts",
    "points", "pro", "analyze", "fundamentals", "large", "language", "model", "models",
}

_GENERIC_ZH_KEYWORDS = {
    "介绍", "简介", "概述", "目录", "参考", "参考文献", "前言", "总结", "其他", "其它",
    "工具", "用法", "示例", "例子", "例题", "原理", "基础", "进阶", "方法", "技术", "攻击",
    "漏洞", "利用", "安全", "题目", "挑战", "知识", "相关", "链接", "文章", "内容", "部分",
    "说明", "注意", "问题", "环境", "配置", "安装", "操作", "步骤", "实践", "经验",
    "本章", "本节", "以下", "可以", "通过", "使用", "进行", "实现", "一个", "以及",
    "总结", "小总结", "参考阅读", "参考资料", "进一步阅读", "延伸阅读", "附录", "练习",
    "思考", "小结", "导航", "首页", "更新", "维护", "贡献", "讨论", "交流", "教程",
    "实战", "构建", "调用", "解决", "参数", "配置", "管理", "执行", "请求", "循环",
    "状态", "更新", "行动", "观察", "简单", "基础", "进阶", "环境", "配置", "安装",
}

_CJK_BAD_PREFIXES = (
    "构建", "调用", "解决", "实现", "使用", "通过", "基于", "针对", "教程", "实战",
    "如何", "怎么", "什么", "为什么", "开始", "完成", "进行", "需要", "可以", "应该",
    "包括", "支持", "提供", "包含", "允许", "导致", "产生", "造成", "获取", "设置",
    "修改", "删除", "添加", "创建", "启动", "运行", "执行", "检查", "验证", "测试",
    "分析", "介绍", "总结", "示例", "练习", "步骤", "方法", "技巧", "注意", "参考",
    "相关", "更多", "进阶", "基础", "前言", "目录", "链接", "文章", "内容", "部分",
    "说明", "问题", "环境", "配置", "安装", "操作", "实践", "经验", "本章", "本节",
    "以下", "一个", "以及", "在", "把", "将", "从", "到", "对", "为", "与", "和",
    "或", "其", "该", "此", "这些", "那些", "参数", "选项", "功能", "特性", "作用",
    "目的", "背景", "概述", "简介", "其他", "其它", "然后", "接着", "最后", "首先",
    "其次", "此外", "同时", "例如", "比如", "如图", "如表", "下图", "上图", "在环境中",
)


def _is_clean_cjk_term(term: str) -> bool:
    if not term or len(term) < 2 or len(term) > 24:
        return False
    if term in _GENERIC_ZH_KEYWORDS:
        return False
    if any(term.startswith(prefix) for prefix in _CJK_BAD_PREFIXES):
        return False
    if term.endswith(("的", "地", "得", "了", "吗", "呢", "吧", "啊")):
        return False
    if re.search(r"[：:，。；;！？!?、\"'“”‘’]", term):
        return False
    if re.fullmatch(r"[\u4e00-\u9fff]+", term) and len(term) > 14:
        return False
    return True


def _heading_keyword_ok(h: str) -> bool:
    if not h or len(h) > 40:
        return False
    if ":" in h or "：" in h:
        return False
    if any(h.startswith(prefix) for prefix in _CJK_BAD_PREFIXES):
        return False
    return True

_GENERIC_HEADINGS = {
    "prerequisites", "additional resources", "when to pivot", "quick start commands",
    "source code red flags", "common vulnerabilities", "resources", "references",
    "see also", "further reading", "troubleshooting", "related", "appendix", "overview",
    "introduction", "summary", "checklist", "tips", "workflow", "tools", "installation",
    "setup", "contents", "table of contents", "quick reference", "when to use",
    "common pitfalls", "field notes", "related files", "supporting files",
    "challenge overview", "binary analysis", "vulnerability", "vulnerabilities",
    "exploitation", "solution", "walkthrough", "challenge information", "challenge info",
    "problem", "analysis", "overview", "background", "preface", "acknowledgements",
}

_GENERIC_HEADING_PREFIX_RE = re.compile(
    r"^(?:main\b|v\d+\b|step\s+\d+|part\s+\d+|challenge\s|binary\s+analysis|"
    r"exploitation\b|vulnerability\b|overview\b|summary\b|background\b|objective\b|"
    r"goals?\b|requirements?\b|prerequisites\b|notes?\b|tips?\b|common\s+|"
    r"quick\s+start\b|source\s+code\b|additional\s+resources\b|when\s+to\b)",
    re.I,
)

# Curated Chinese technical terms; matched as substrings in prose/headings to avoid
# noisy n-gram guesses like "那么短地址攻击".
_CJK_TECH_TERMS = sorted(
    {
        "栈溢出", "堆溢出", "缓冲区溢出", "格式化字符串", "堆利用", "栈利用", "整数溢出",
        "整数下溢", "整数上溢", "空指针", "释放后使用", "二次释放", "越界读写", "越界访问",
        "任意地址写", "任意地址读", "信息泄露", "地址泄露", "提权", "内核提权", "沙箱逃逸",
        "容器逃逸", "命令注入", "代码注入", "SQL注入", "sql注入", "模板注入", "命令执行",
        "反序列化", "原型链污染", "跨站脚本", "跨站请求伪造", "服务端请求伪造", "文件包含",
        "文件上传", "任意文件读取", "路径遍历", "条件竞争", "逻辑漏洞", "未授权访问",
        "认证绕过", "权限绕过", "弱口令", "暴力破解", "短地址攻击", "重入攻击", "重入",
        "随机数预测", "侧信道攻击", "侧信道", "差分攻击", "线性分析", "格攻击", "格密码",
        "椭圆曲线", "离散对数", "长度扩展攻击", "哈希长度扩展", "共模攻击", "低加密指数攻击",
        "维纳攻击", "广播攻击", "选择明文攻击", "流密码", "分组密码", "古典密码", "凯撒密码",
        "维吉尼亚", "栅栏密码", "摩斯电码", "隐写术", "图片隐写", "音频隐写", "流量分析",
        "内存取证", "磁盘取证", "文件恢复", "逆向工程", "反调试", "反编译", "代码混淆",
        "控制流平坦化", "符号执行", "动态调试", "静态分析", "加密壳", "虚拟机保护", "安卓逆向",
        "智能合约", "委托调用", "预言机操纵", "闪电贷", "提示词注入", "对抗样本", "模型窃取",
        "数据投毒", "成员推断", "漏洞挖掘", "权限提升", "返回地址覆盖", "ROP链", "栈迁移",
        "堆风水", "内存布局", "文件格式", "协议分析", "正则表达式", "编码转换", "古典密码学",
        "现代密码学", "取证明", "工控安全", "车联网安全", "浏览器安全", "内核安全", "容器安全",
    },
    key=len,
    reverse=True,
)

_HEX_NOISE_RE = re.compile(r"^(?:0?x)?[0-9a-fA-F]{6,}$")


def _tokens_from_text(text: str) -> list[str]:
    out: list[str] = []
    for m in re.finditer(r"[A-Za-z][A-Za-z0-9_.+/-]{1,31}", text):
        tok = m.group(0).strip(".-/+")
        if len(tok) < 2:
            continue
        low = tok.casefold()
        if low in _STOPWORDS:
            continue
        if any(x in low for x in ("http", "www.", ".com", "github.com", "img.", "src=", "class=", "href=")):
            continue
        if re.fullmatch(r"[a-z]", tok):
            continue
        out.append(tok)
    return out


def _valid_latin_keyword(tok: str) -> bool:
    if not tok:
        return False
    low = tok.casefold()
    if low in _STOPWORDS:
        return False
    if len(tok) < 2 or (len(tok) == 2 and not tok.isupper()):
        return False
    if _HEX_NOISE_RE.match(tok) and (len(tok) > 12 or low.startswith(("0x", "x"))):
        return False
    if any(ch in tok for ch in "/\\@") or "://" in tok:
        return False
    if low.endswith((".md", ".py", ".sh", ".json", ".html", ".htm", ".txt", ".yml", ".yaml", ".lock")):
        return False
    if low.startswith(("http", "www.")):
        return False
    if len(tok) > 40:
        return False
    if re.fullmatch(r"[0-9a-fA-F]+", tok) and len(tok) >= 6:
        return False
    return True


def _inline_code_terms(text: str) -> list[str]:
    counts: dict[str, tuple[int, str]] = {}
    for m in re.finditer(r"`([^`\n]{1,48})`", text):
        term = clean_text(m.group(1), max_len=48)
        if not term or len(term) < 2 or len(term) > 42:
            continue
        low = term.casefold()
        if low in _STOPWORDS or low.startswith(("http://", "https://")):
            continue
        if any(ch in term for ch in "\n\r") or " " in term:
            continue
        if len(term) >= 14 and _HEX_NOISE_RE.match(term):
            continue
        if term.startswith(("-", "--")):
            continue
        if "/" in term and len(term) > 28:
            continue
        if re.fullmatch(r"[\W_]+", term):
            continue
        prev = counts.get(low)
        counts[low] = ((prev[0] if prev else 0) + 1, prev[1] if prev else term)
    ranked = sorted(counts.items(), key=lambda kv: (-kv[1][0], kv[1][1].casefold()))
    return [original for _, (_, original) in ranked[:16]]


def _cjk_terms_in(text: str, limit: int = 14) -> list[str]:
    found: list[tuple[int, int, str]] = []
    for term in _CJK_TECH_TERMS:
        count = text.count(term)
        if count:
            found.append((count, len(term), term))
    found.sort(key=lambda item: (-item[0], -item[1]))
    out: list[str] = []
    seen: set[str] = set()
    for _, _, term in found:
        if term in seen:
            continue
        seen.add(term)
        out.append(term)
        if len(out) >= limit:
            break
    return out


def path_keywords(source_path: str) -> list[str]:
    p = source_path.replace("\\", "/")
    if p.startswith("docs/zh/docs/"):
        p = p[len("docs/zh/docs/") :]
    else:
        p = p.lstrip("./")
    for ext in (".md", ".py", ".sh"):
        if p.endswith(ext):
            p = p[: -len(ext)]
    parts = [part for part in p.split("/") if part]
    drop = {
        "docs", "zh", "zh-tw", "en", "index", "readme", "skill", "md", "py", "sh",
        "pwnable-tw", "field-notes", "tools", "tool", "introduction", "intro", "summary",
        "scripts", "script", "solve-challenge", "difficulty-routing",
    }
    generic_parts = {
        "basic", "advanced", "readme", "introduction", "intro", "overview", "summary",
        "user", "mode", "simple", "example", "examples", "other", "others", "misc",
        "prefix", "part", "chapter", "section", "guide", "notes",
    }
    out: list[str] = []
    for part in parts:
        if part in drop:
            continue
        low = part.casefold()
        if low in _STOPWORDS:
            continue
        tokens = [tok for tok in re.split(r"[-_]+", part) if len(tok) >= 2 and tok.casefold() not in _STOPWORDS]
        # Prefer the compound slug if it is specific; otherwise fall back to tokens.
        if len(tokens) >= 2 or (tokens and len(tokens[0]) >= 4):
            pretty = " ".join(tokens)
            if 2 <= len(pretty) <= 40 and tokens != [part]:
                out.append(pretty)
        for tok in re.split(r"[-_]+", part):
            tl = tok.casefold()
            if len(tok) < 2 or tok.isdigit() or tl in _STOPWORDS or tl in generic_parts:
                continue
            if _HEX_NOISE_RE.match(tok):
                continue
            out.append(tok)
    return out


def programmatic_keywords(parsed: dict[str, Any], source_path: str, default_category: str, repo_key: str) -> list[str]:
    terms: list[str] = []
    title = parsed.get("title") or ""
    title_clean = clean_text(title, max_len=60)
    if title_clean:
        if len(title_clean) <= 48:
            terms.append(title_clean)
        for chunk in re.split(r"[\s/|,，、:：;；()（）\[\]【】<>—–]+", title_clean):
            chunk = clean_text(chunk, max_len=40)
            if (
                2 <= len(chunk) <= 24
                and count_cjk(chunk) >= 2
                and _is_clean_cjk_term(chunk)
            ):
                terms.append(chunk)
        for tok in _tokens_from_text(title_clean):
            if _valid_latin_keyword(tok):
                terms.append(tok)

    terms.extend(path_keywords(source_path))

    # Frontmatter provides curated tags/attributes for many ctf-skills files.
    fm = parsed.get("frontmatter") or {}
    if isinstance(fm, dict):
        fm_tags = fm.get("tags")
        if isinstance(fm_tags, list):
            for item in fm_tags[:10]:
                if isinstance(item, (str, int, float)):
                    terms.append(str(item))
        elif isinstance(fm_tags, str):
            terms.append(fm_tags)
        for key in ("platform", "arch", "libc"):
            val = fm.get(key)
            if isinstance(val, str) and 2 <= len(val.strip()) <= 32:
                terms.append(val.strip())

    headings = [h if isinstance(h, str) else h.get("text", "") for h in parsed.get("headings", [])]
    heading_bag: list[str] = []
    for h in headings[:24]:
        h = clean_text(h, max_len=60)
        if not h or len(h) < 2:
            continue
        hlow = h.casefold()
        if (
            hlow in _STOPWORDS
            or hlow in _GENERIC_HEADINGS
            or h in _GENERIC_ZH_KEYWORDS
            or _GENERIC_HEADING_PREFIX_RE.match(hlow)
        ):
            continue
        heading_bag.append(h)
        if len(h) <= 32 and _heading_keyword_ok(h):
            terms.append(h)
        for tok in _tokens_from_text(h):
            if _valid_latin_keyword(tok):
                terms.append(tok)
        for chunk in re.split(r"[\s/|,，、:：;；()（）\[\]【】<>—–]+", h):
            chunk = clean_text(chunk, max_len=36)
            if (
                2 <= len(chunk) <= 24
                and count_cjk(chunk) >= 2
                and _is_clean_cjk_term(chunk)
            ):
                terms.append(chunk)

    # Technical backticked terms across the whole document (tool names, symbols, constants).
    body_text = parsed.get("body_text") or ""
    terms.extend(_inline_code_terms(body_text))

    # Curated Chinese technique terms from title/headings/prose.
    prose_bag = " ".join(parsed.get("paragraphs", [])[:4])
    cjk_bag = title_clean + " " + " ".join(heading_bag) + " " + prose_bag
    terms.extend(_cjk_terms_in(cjk_bag, limit=14))

    # Latin tokens ranked by occurrence in headings + early prose.
    token_counts: dict[str, tuple[int, str]] = {}
    bag = " ".join(heading_bag[:20] + parsed.get("paragraphs", [])[:3])
    for tok in _tokens_from_text(bag):
        if not _valid_latin_keyword(tok):
            continue
        low = tok.casefold()
        count, original = token_counts.get(low, (0, tok))
        token_counts[low] = (count + 1, original)
    ranked = sorted(token_counts.items(), key=lambda kv: (-kv[1][0], kv[1][1].casefold()))
    for _, (_, original) in ranked[:24]:
        terms.append(original)

    # Normalise / filter.
    out: list[str] = []
    seen: set[str] = set()
    for term in terms:
        term = clean_text(term, max_len=48).strip("\"'`“”‘’")
        if not term or len(term) < 2:
            continue
        low = term.casefold()
        if low in _STOPWORDS or term in _GENERIC_ZH_KEYWORDS:
            continue
        if low in _GENERIC_HEADINGS:
            continue
        if re.fullmatch(r"[\W_]+", term):
            continue
        if len(term) > 44:
            continue
        if low.startswith(("http://", "https://")):
            continue
        if len(term) == 1:
            continue
        if re.fullmatch(r"\d+", term):
            continue
        if ":" in term or "：" in term or '"' in term or "'" in term:
            continue
        if count_cjk(term) >= 2 and not _is_clean_cjk_term(term):
            continue
        if low in ALLOWED_CATEGORIES or low in {"ai", "ml"}:
            # Category names are stored separately in `category`; avoid generic keywords.
            continue
        # Drop noisy long hex literals / addresses from keyword fields.
        if _HEX_NOISE_RE.match(term) and len(term) > 12:
            continue
        if low in seen:
            continue
        seen.add(low)
        out.append(term)
        if len(out) >= 24:
            break

    if len(out) < 4:
        for fallback in (title_clean, Path(source_path).stem, default_category, repo_key):
            fb = clean_text(fallback, max_len=48)
            if fb and fb.casefold() not in seen:
                seen.add(fb.casefold())
                out.append(fb)
            if len(out) >= 6:
                break
    return out[:24] or [default_category or "ctf"]


def programmatic_tags(parsed: dict[str, Any], source_path: str, default_category: str, repo_key: str, kind: str = "md") -> list[str]:
    tags = [default_category, repo_key]
    p = source_path.replace("\\", "/")
    if kind == "script":
        tags.append("script")
        ext = Path(p).suffix.lstrip(".").lower()
        if ext:
            tags.append(ext)
    elif p.endswith("SKILL.md"):
        tags.append("skill")
    elif "/pwnable-tw/" in p:
        tags.append("writeup")
        tags.append("pwnable.tw")
    elif repo_key == "ctf-skills":
        tags.append("reference")
    else:
        tags.append("wiki")
    for part in p.split("/"):
        if part in ("ctf-pwn", "ctf-web", "ctf-reverse", "ctf-crypto", "ctf-forensics", "ctf-misc",
                    "ctf-osint", "ctf-ai-ml", "ctf-malware", "ctf-similar-search", "ctf-writeup",
                    "solve-challenge", "pwn", "crypto", "reverse", "misc", "web", "blockchain",
                    "ai", "android", "executable", "assembly", "ics", "introduction"):
            pretty = part.replace("ctf-", "")
            if pretty and pretty not in tags:
                tags.append(pretty)
            break
    return clean_list(tags, max_items=8, max_len=40)


def programmatic_fingerprints(parsed: dict[str, Any], keywords: list[str], commands: list[str], title: str) -> list[str]:
    out: list[str] = []
    if title:
        out.append(clean_text(title, max_len=80))
    for kw in keywords[:8]:
        out.append(f"关键词:{kw}")
    for cmd in commands[:2]:
        tool = cmd.split()[0] if cmd.split() else ""
        if tool:
            out.append(f"工具/命令:{tool}")
    out = clean_list(out, max_items=10, max_len=100)
    if len(out) < 3:
        for kw in keywords[:5]:
            item = clean_text(kw, max_len=80)
            if item and item not in out:
                out.append(item)
    return out[:10]


# ---------------------------------------------------------------------------
# Chunking and prompt input construction
# ---------------------------------------------------------------------------


def make_entry_id(repo_key: str, source_path: str) -> str:
    p = source_path.replace("\\", "/").strip("/")
    if repo_key == "ctf-wiki":
        prefix = "docs/zh/docs/"
        rel = p[len(prefix) :] if p.startswith(prefix) else p
        if rel.endswith(".md"):
            rel = rel[:-3]
        return f"ctfwiki:{rel}"
    return f"ctfskill:{p}"


def _truncate_code_blocks_in_text(text: str, max_code_chars: int = 700) -> str:
    lines = text.splitlines()
    out: list[str] = []
    in_code = False
    fence_char = ""
    fence_len = 0
    buf: list[str] = []
    for line in lines:
        m = _FENCE_RE.match(line)
        if m:
            marker = m.group(1)
            if not in_code:
                in_code = True
                fence_char = marker[0]
                fence_len = len(marker)
                buf = [line]
                continue
            if in_code and marker[0] == fence_char and len(marker) >= fence_len and line.strip().strip(fence_char) == "":
                buf.append(line)
                code_text = "\n".join(buf)
                if len(code_text) > max_code_chars:
                    code_text = code_text[:max_code_chars] + "\n``` [code truncated]"
                out.append(code_text)
                in_code = False
                buf = []
                continue
        if in_code:
            buf.append(line)
        else:
            out.append(line)
    if in_code and buf:
        out.append("\n".join(buf)[:max_code_chars])
    return "\n".join(out)


def prepare_body_for_chunks(body: str) -> str:
    _, body = parse_frontmatter(body)
    body = _HTML_COMMENT_RE.sub("", body)
    body = _IMAGE_RE.sub("", body)
    body = _truncate_code_blocks_in_text(body, max_code_chars=700)
    lines: list[str] = []
    for line in body.splitlines():
        s = line.strip()
        if _TOC_LINE_RE.match(s) or _ANCHOR_LINK_RE.search(s):
            continue
        if len(s) > 500:
            s = s[:500] + " …"
            line = s
        lines.append(line)
    text = "\n".join(lines)
    text = re.sub(r"\n{3,}", "\n\n", text)
    return text.strip()


_SIGNAL_HEADING_RE = re.compile(
    r"triage|detect|exploit|usage|attack|bypass|payload|technique|example|cheat|quick|"
    r"workflow|pattern|trick|exploit|reverse|leak|overflow|inject|jail|sandbox|privesc|"
    r"内核|用户态|堆|栈|溢出|利用|注入|绕过|攻击|漏洞|原理|方法|例子|例题|步骤|检测|"
    r"工具|命令|格式化|提权|逃逸|混淆|反调试|加密|解密|签名|随机数|侧信道|反序列化|"
    r"short address|reentrancy|delegatecall|create2|rop|srop|format|heap|tcache|fastbin|"
    r"unlink|ret2|libc|shellcode|seccomp|sandbox|kernel|android|smali|dex|apk|wasm|llm|"
    r"prompt|adversarial|model",
    re.I,
)


def split_sections(body: str, max_chunk_chars: int = 2300) -> list[dict[str, Any]]:
    prepared = prepare_body_for_chunks(body)
    if not prepared:
        return []
    lines = prepared.splitlines()
    sections: list[dict[str, Any]] = []
    current_heading = ""
    current_lines: list[str] = []
    in_code = False
    for line in lines:
        fm = _FENCE_RE.match(line)
        if fm:
            in_code = not in_code
            current_lines.append(line)
            continue
        hm = _HEADING_RE.match(line) if not in_code else None
        if hm and len(hm.group(1)) <= 3:
            if current_lines:
                sections.append({"heading": current_heading, "text": "\n".join(current_lines).strip()})
            current_heading = clean_text(_strip_markdown_inline(hm.group(2)), max_len=100)
            current_lines = [line]
        else:
            current_lines.append(line)
    if current_lines:
        sections.append({"heading": current_heading, "text": "\n".join(current_lines).strip()})

    chunks: list[dict[str, Any]] = []
    for section in sections:
        text = section["text"]
        if not text.strip():
            continue
        heading = section["heading"]
        if len(text) <= max_chunk_chars:
            chunks.append({"heading": heading, "text": text})
            continue
        # Split overly long sections at paragraph boundaries.
        paragraphs = re.split(r"\n\s*\n", text)
        buf = ""
        for para in paragraphs:
            if not buf:
                if len(para) > max_chunk_chars:
                    # Hard split very long blocks.
                    for i in range(0, len(para), max_chunk_chars):
                        chunks.append({"heading": heading, "text": para[i : i + max_chunk_chars]})
                else:
                    buf = para
                continue
            if len(buf) + len(para) + 2 <= max_chunk_chars:
                buf += "\n\n" + para
            else:
                chunks.append({"heading": heading, "text": buf})
                if len(para) > max_chunk_chars:
                    for i in range(0, len(para), max_chunk_chars):
                        chunks.append({"heading": heading, "text": para[i : i + max_chunk_chars]})
                    buf = ""
                else:
                    buf = para
        if buf:
            chunks.append({"heading": heading, "text": buf})

    for idx, chunk in enumerate(chunks):
        text = chunk["text"]
        chunk["index"] = idx
        chunk["chars"] = len(text)
        chunk["has_code"] = "```" in text or "~~~" in text
        chunk["signal"] = 2 if _SIGNAL_HEADING_RE.search(chunk["heading"] or "") else 0
        if chunk["has_code"]:
            chunk["signal"] += 1
        # Slight preference for early chunks while keeping later technical chunks possible.
        chunk["score"] = chunk["signal"] * 100 + max(0, 60 - idx * 2) + min(len(text), 2400) // 200
    return chunks


def select_digest_chunks(body: str, max_body_chars: int = 3600) -> tuple[list[dict[str, Any]], int]:
    chunks = split_sections(body, max_chunk_chars=2300)
    if not chunks:
        return [], 0
    total = len(chunks)
    # First non-empty chunk is the introduction; then high-signal chunks; then fill.
    chosen: list[int] = [0]
    order = sorted(range(1, len(chunks)), key=lambda i: (-chunks[i]["score"], i))
    used = len(chunks[0]["text"])
    for i in order:
        if len(chosen) >= 4:
            break
        size = len(chunks[i]["text"])
        if used + size <= max_body_chars or len(chosen) == 1:
            chosen.append(i)
            used += size
    # If still room and budget allows, add remaining in order.
    if len(chosen) < 3:
        for i in range(len(chunks)):
            if i not in chosen and used + len(chunks[i]["text"]) <= max_body_chars + 400:
                chosen.append(i)
                used += len(chunks[i]["text"])
                if len(chosen) >= 4:
                    break
    chosen = sorted(set(chosen))
    selected: list[dict[str, Any]] = []
    remaining = max_body_chars
    for pos, i in enumerate(chosen):
        chunk = chunks[i]
        text = chunk["text"]
        if len(text) > remaining:
            if remaining < 300:
                break
            text = text[:remaining].rstrip() + "\n…[截断]"
        selected.append({"heading": chunk["heading"], "text": text, "index": chunk["index"]})
        remaining -= len(text)
        if remaining <= 200:
            break
    return selected, total


def select_map_chunks(body: str, max_chunks: int = 3, max_chunk_chars: int = 3200) -> tuple[list[dict[str, Any]], int]:
    chunks = split_sections(body, max_chunk_chars=max_chunk_chars)
    if not chunks:
        return [], 0
    total = len(chunks)
    if len(chunks) <= max_chunks:
        chosen = list(range(len(chunks)))
    else:
        chosen = [0]
        rest = [i for i in range(1, len(chunks))]
        rest.sort(key=lambda i: (-chunks[i]["score"], i))
        for i in rest:
            if len(chosen) >= max_chunks:
                break
            chosen.append(i)
        chosen = sorted(set(chosen))
    out = []
    for i in chosen:
        out.append({
            "heading": chunks[i]["heading"],
            "text": chunks[i]["text"][:max_chunk_chars],
            "index": i,
            "total_source_chunks": total,
        })
    return out, total


def build_entry_digest(candidate: dict[str, Any], body: str, *, chunk_summaries: list[dict[str, Any]] | None = None) -> str:
    headings = candidate.get("headings") or []
    headings_line = " | ".join(headings[:24])
    meta_lines = [
        f"来源仓库: {candidate.get('source_repo', '')}",
        f"源文件路径: {candidate.get('source_path', '')}",
        f"默认类别: {candidate.get('default_category', '')}",
        f"原始标题: {candidate.get('title_hint', '')}",
        f"语言: {candidate.get('language', '')}",
    ]
    if headings_line:
        meta_lines.append(f"章节标题: {headings_line}")
    cmds = candidate.get("commands") or []
    if cmds:
        meta_lines.append("程序抽取命令/语法: " + " ; ".join(cmds[:5]))
    meta = "\n".join(meta_lines)

    if chunk_summaries:
        parts = []
        for idx, item in enumerate(chunk_summaries):
            hab = item.get("heading") or "（无标题）"
            parts.append(
                f"[分块摘要 {idx + 1} | 标题: {hab}]\n"
                f"摘要: {item.get('summary', '')}\n"
                f"关键词: {', '.join(item.get('keywords', [])[:12])}\n"
                f"要点: {'；'.join(item.get('highlights', [])[:3])}"
            )
        return meta + "\n\n长文分块摘要（由本地模型逐块生成后合并）:\n" + "\n\n".join(parts)

    selected, total = select_digest_chunks(body)
    if not selected:
        excerpt = candidate.get("excerpt", "")
        return meta + "\n\n正文摘录:\n" + excerpt
    parts = []
    for idx, chunk in enumerate(selected):
        hab = chunk.get("heading") or "（无标题）"
        parts.append(f"[分块 {idx + 1}/{len(selected)} | 标题: {hab}]\n{chunk['text']}")
    note = ""
    if total > len(selected):
        note = f"\n（原文共 {total} 个分块，以上按标题与信息密度选取 {len(selected)} 个代表性分块，其余章节标题见上。）"
    return meta + "\n\n正文摘录（按标题分块选取，可能不完整）:" + note + "\n" + "\n\n".join(parts)


# ---------------------------------------------------------------------------
# Model output validation / merging helpers
# ---------------------------------------------------------------------------


def normalize_model_payload(raw: Any, candidate: dict[str, Any]) -> tuple[dict[str, Any], list[str]]:
    """Validate and clean one model JSON object against the entry schema.

    Returns (payload, problems). Raises ValueError if the payload is unusable.
    """
    problems: list[str] = []
    if not isinstance(raw, dict):
        raise ValueError("model payload is not a JSON object")

    default_title = clean_text(candidate.get("title_hint") or "", max_len=100)
    title = clean_text(raw.get("title"), max_len=100)
    if len(title) < 2:
        title = default_title
        problems.append("title_fallback")

    summary = clean_text(raw.get("summary"), max_len=420)
    if len(summary) < 8:
        problems.append("summary_short")

    keywords = clean_list(raw.get("keywords"), max_items=24, max_len=60, min_len=2, split_strings=True)
    if not keywords:
        problems.append("keywords_empty")

    tags = clean_list(raw.get("tags"), max_items=10, max_len=40, min_len=2, split_strings=True)
    commands = clean_list(raw.get("commands"), max_items=12, max_len=240, min_len=2, split_strings=False)
    fingerprints = clean_list(raw.get("fingerprints"), max_items=12, max_len=100, min_len=2, split_strings=False)
    highlights = clean_list(raw.get("highlights"), max_items=5, max_len=200, min_len=4, split_strings=False)

    category_raw = raw.get("category")
    if not isinstance(category_raw, str):
        category_raw = str(category_raw) if category_raw is not None else ""

    if not summary or not keywords:
        raise ValueError(f"missing required model fields: {problems}")

    payload = {
        "title": title,
        "summary": summary,
        "keywords": keywords,
        "category_raw": clean_text(category_raw, max_len=60),
        "tags": tags,
        "commands": commands,
        "fingerprints": fingerprints,
        "highlights": highlights,
    }
    return payload, problems


def validate_final_entry(entry: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    required_str = ["id", "title", "summary", "source", "excerpt", "category", "language",
                    "source_repo", "source_path", "license", "generated_by", "updated_at"]
    for field in required_str:
        val = entry.get(field)
        if not isinstance(val, str) or not val.strip():
            errors.append(f"{field} missing/empty")
    if not isinstance(entry.get("source"), str) or not entry["source"].startswith("https://"):
        errors.append("source must be https URL")
    kws = entry.get("keywords")
    if not isinstance(kws, list) or not kws:
        errors.append("keywords empty")
    else:
        seen: set[str] = set()
        for kw in kws:
            if not isinstance(kw, str) or not kw.strip():
                errors.append("empty keyword")
                break
            low = kw.strip().casefold()
            if low in seen:
                errors.append(f"duplicate keyword: {kw}")
                break
            seen.add(low)
    for list_field in ("sources", "tags", "commands", "fingerprints", "highlights"):
        val = entry.get(list_field)
        if not isinstance(val, list):
            errors.append(f"{list_field} must be list")
    for src in entry.get("sources", []):
        if not isinstance(src, dict) or not isinstance(src.get("url"), str) or not src["url"].startswith(("https://", "http://")):
            errors.append("invalid source item")
            break
        if not isinstance(src.get("title"), str) or not src["title"].strip():
            errors.append("source title empty")
            break
    if entry.get("category") not in ALLOWED_CATEGORIES:
        errors.append(f"invalid category: {entry.get('category')}")
    if entry.get("schema_version") == KB_SCHEMA_VERSION:
        for field in V2_TEXT_FIELDS:
            val = entry.get(field)
            if not isinstance(val, str) or not val.strip():
                errors.append(f"{field} missing/empty (v2)")
        if entry.get("difficulty") not in ALLOWED_DIFFICULTIES:
            errors.append(f"invalid difficulty: {entry.get('difficulty')}")
        if entry.get("review_status") not in ALLOWED_REVIEW_STATUSES:
            errors.append(f"invalid review_status: {entry.get('review_status')}")
        for field in V2_LIST_FIELDS:
            if not isinstance(entry.get(field), list):
                errors.append(f"{field} must be list (v2)")
        if not isinstance(entry.get("highlights"), list) or not entry.get("highlights"):
            errors.append("highlights missing/empty (v2)")
        if not isinstance(entry.get("sources"), list) or not entry.get("sources"):
            errors.append("sources missing/empty (v2)")
    return errors
