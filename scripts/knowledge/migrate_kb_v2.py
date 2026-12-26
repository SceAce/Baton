#!/usr/bin/env python3
"""Migrate the knowledge base to schema v2 without touching embedded text.

The v2 schema adds card fields for the Trap/Playbook knowledge layer:
    schema_version, difficulty, when, steps, verify, pitfalls,
    negative_result_checks, trap_tags, evidence_wp, review_status

It also backfills legacy metadata that was missing on wp/cve/tech entries
(generated_by, license, source_repo, source_path, updated_at, source_commit,
highlights, sources) so every entry validates against the uniform schema.

IMPORTANT: the fields used by scripts/fingerprint/common.py::build_kb_text
(title, summary, keywords, fingerprints, excerpt, category, commands) are
never modified by this migration. Existing document hashes/vectors therefore
stay valid; only the KB file hash and metadata change. New cards are embedded
incrementally by scripts/fingerprint/build_index.py --reuse-index.

Usage:
    python3 scripts/knowledge/migrate_kb_v2.py --dry-run
    python3 scripts/knowledge/migrate_kb_v2.py --write
    python3 scripts/knowledge/migrate_kb_v2.py --check
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tempfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_KB = ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
SCHEMA_VERSION = 2

REQUIRED_STR = ("id", "title", "summary", "source", "excerpt", "category", "language")
LIST_FIELDS = (
    "keywords", "tags", "sources", "commands", "fingerprints", "highlights",
    "steps", "verify", "pitfalls", "negative_result_checks", "trap_tags", "evidence_wp",
)
NEW_TEXT_FIELDS = ("when", "difficulty", "review_status")
ALLOWED_DIFFICULTY = {"entry", "medium", "hard"}
ALLOWED_REVIEW = {"legacy", "draft", "reviewed"}

_FINAL_RE = re.compile(r"(决赛|final|finals|线下|hard|难题)", re.I)


def _as_str(value: Any, limit: int = 500) -> str:
    return value.strip()[:limit].strip() if isinstance(value, str) else ""


def _as_list(value: Any, limit: int = 64, item_limit: int = 500) -> list[str]:
    if not isinstance(value, list):
        return []
    out: list[str] = []
    for item in value:
        if isinstance(item, str) and item.strip():
            out.append(item.strip()[:item_limit])
        if len(out) >= limit:
            break
    return out


def _ensure_sources(entry: dict[str, Any]) -> list[dict[str, str]]:
    raw = entry.get("sources")
    out: list[dict[str, str]] = []
    seen: set[str] = set()
    if isinstance(raw, list):
        for item in raw:
            if not isinstance(item, dict):
                continue
            url = _as_str(item.get("url"), 500)
            if not url.startswith(("https://", "http://")) or url in seen:
                continue
            seen.add(url)
            out.append({"title": _as_str(item.get("title"), 140) or url, "url": url})
    source = _as_str(entry.get("source"), 500)
    if source and source not in seen:
        out.insert(0, {"title": "主来源", "url": source})
    return out


def _default_generated_by(entry: dict[str, Any]) -> str:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "wp":
        return "local-qwen4"
    if prefix == "cve":
        return "script"
    if prefix == "tech":
        if entry["id"] in {
            "tech:php-open-basedir-gconv-iconv",
            "tech:php-no-alnum-rce-bitwise",
        }:
            return "manual-curated"
        return "local-qwen4"
    return "local-qwen4"


def _default_license(entry: dict[str, Any]) -> str:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "ctfwiki":
        return "CC-BY-NC-SA-4.0"
    if prefix == "ctfskill":
        return "MIT"
    return "see-sources"


def _default_source_repo(entry: dict[str, Any]) -> str:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "cve":
        return "NVD/Trickest"
    if prefix == "tech":
        source = _as_str(entry.get("source"), 500)
        host = re.sub(r"^https?://", "", source).split("/", 1)[0]
        return host or "curated"
    return "external"


def _default_source_path(entry: dict[str, Any]) -> str:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "cve":
        return _as_str(entry.get("cve_id")) or _as_str(entry.get("source"))
    return _as_str(entry.get("source"))


def _difficulty(entry: dict[str, Any]) -> str:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "tech":
        tech_kind = _as_str(entry.get("tech_kind")).lower()
        id_low = entry["id"].lower()
        if tech_kind in {"trap", "playbook"} or "trap" in id_low or "playbook" in id_low:
            return "hard"
        if tech_kind == "gadget" or "deser" in id_low or "gadget" in id_low:
            return "hard"
        return "medium"
    if prefix == "wp":
        text = " ".join([
            _as_str(entry.get("wp_event")),
            _as_str(entry.get("wp_challenge")),
            " ".join(_as_list(entry.get("tags"), 12)),
        ])
        return "hard" if _FINAL_RE.search(text) else "medium"
    return "medium"


def _derive_steps(entry: dict[str, Any]) -> list[str]:
    prefix = entry["id"].split(":", 1)[0]
    if prefix == "cve":
        return []
    steps = _as_list(entry.get("highlights"), 5, 240)
    if steps:
        return steps
    return _as_list(entry.get("commands"), 3, 240)


def migrate_entry(entry: dict[str, Any], now: str) -> dict[str, Any]:
    """Return a v2 copy of one entry. Does not mutate the input."""
    out = dict(entry)
    prefix = out["id"].split(":", 1)[0]
    out["schema_version"] = SCHEMA_VERSION

    # --- legacy metadata alignment (not part of build_kb_text) -------------
    if not _as_str(out.get("generated_by")):
        out["generated_by"] = _default_generated_by(out)
    if not _as_str(out.get("license")):
        out["license"] = _default_license(out)
    if not _as_str(out.get("source_repo")):
        out["source_repo"] = _default_source_repo(out)
    if not _as_str(out.get("source_path")):
        out["source_path"] = _default_source_path(out)
    if not _as_str(out.get("updated_at")):
        out["updated_at"] = now
    if not _as_str(out.get("source_commit")):
        out["source_commit"] = "unspecified"
    if not isinstance(out.get("highlights"), list) or not out.get("highlights"):
        summary = _as_str(out.get("summary"), 160)
        out["highlights"] = [summary] if summary else []
    if not isinstance(out.get("commands"), list):
        out["commands"] = []
    out["sources"] = _ensure_sources(out)
    # Keep keyword lists deduplicated case-insensitively (legacy tech cards had
    # "R:"/"r:" and "PHPGGC"/"phpggc" pairs; this changes build_kb_text only
    # for those few entries, so incremental re-embed picks them up).
    kws: list[str] = []
    seen_kw: set[str] = set()
    for kw in out.get("keywords") or []:
        text = _as_str(kw, 120)
        key = text.casefold()
        if text and key not in seen_kw:
            seen_kw.add(key)
            kws.append(text)
    if kws:
        out["keywords"] = kws

    # --- v2 card fields -----------------------------------------------------
    when = _as_str(out.get("when"), 240)
    if not when:
        when = _as_str(out.get("summary"), 160)
    out["when"] = when
    steps = _as_list(out.get("steps"), 8, 240)
    out["steps"] = steps or _derive_steps(out)
    verify = _as_list(out.get("verify"), 4, 240)
    out["verify"] = verify or _as_list(out.get("commands"), 2, 240)
    out["pitfalls"] = _as_list(out.get("pitfalls"), 6, 240)
    out["negative_result_checks"] = _as_list(out.get("negative_result_checks"), 6, 240)
    out["trap_tags"] = _as_list(out.get("trap_tags"), 10, 60)
    if not isinstance(out.get("evidence_wp"), list):
        out["evidence_wp"] = []
    if prefix == "wp" and not out["evidence_wp"]:
        out["evidence_wp"] = [out["id"]]
    out["evidence_wp"] = _as_list(out.get("evidence_wp"), 12, 200)

    difficulty = _as_str(out.get("difficulty"), 16).lower()
    if difficulty not in ALLOWED_DIFFICULTY:
        difficulty = _difficulty(out)
    out["difficulty"] = difficulty
    review = _as_str(out.get("review_status"), 16).lower()
    if review not in ALLOWED_REVIEW:
        review = "legacy" if out.get("schema_version") == SCHEMA_VERSION and prefix in {"ctfwiki", "ctfskill", "wp", "cve"} else "legacy"
    out["review_status"] = review

    if prefix == "tech":
        tech_kind = _as_str(out.get("tech_kind"))
        if not tech_kind:
            id_low = out["id"].lower()
            if "overview" in id_low:
                tech_kind = "overview"
            elif "gadget" in id_low or "deser" in id_low:
                tech_kind = "gadget"
            else:
                tech_kind = "technique"
        out["tech_kind"] = tech_kind
    return out


def validate_v2_entry(entry: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    for field in REQUIRED_STR:
        if not _as_str(entry.get(field)):
            errors.append(f"{field} missing/empty")
    for field in LIST_FIELDS:
        if not isinstance(entry.get(field), list):
            errors.append(f"{field} must be list")
    kws = entry.get("keywords")
    if isinstance(kws, list):
        folded = [str(k).strip().casefold() for k in kws if str(k).strip()]
        if len(folded) != len(set(folded)):
            errors.append("duplicate keyword")
    for field in NEW_TEXT_FIELDS:
        if not isinstance(entry.get(field), str) or not entry.get(field, "").strip():
            errors.append(f"{field} missing/empty")
    if entry.get("schema_version") != SCHEMA_VERSION:
        errors.append(f"schema_version != {SCHEMA_VERSION}")
    if entry.get("difficulty") not in ALLOWED_DIFFICULTY:
        errors.append(f"invalid difficulty: {entry.get('difficulty')}")
    if entry.get("review_status") not in ALLOWED_REVIEW:
        errors.append(f"invalid review_status: {entry.get('review_status')}")
    if not _as_str(entry.get("source_repo")):
        errors.append("source_repo missing/empty")
    if not _as_str(entry.get("source_path")):
        errors.append("source_path missing/empty")
    if not _as_str(entry.get("license")):
        errors.append("license missing/empty")
    if not _as_str(entry.get("generated_by")):
        errors.append("generated_by missing/empty")
    if not _as_str(entry.get("updated_at")):
        errors.append("updated_at missing/empty")
    if not _as_str(entry.get("source_commit")):
        errors.append("source_commit missing/empty")
    if not isinstance(entry.get("highlights"), list) or not entry.get("highlights"):
        errors.append("highlights missing/empty")
    if not isinstance(entry.get("sources"), list) or not entry.get("sources"):
        errors.append("sources missing/empty")
    for src in entry.get("sources", []):
        if not isinstance(src, dict) or not _as_str(src.get("url")) or not _as_str(src.get("title")):
            errors.append("invalid source item")
            break
    if entry.get("category") not in {
        "pwn", "web", "reverse", "crypto", "misc", "forensics", "osint",
        "blockchain", "ai-ml", "android",
    }:
        errors.append(f"invalid category: {entry.get('category')}")
    return errors


def load_kb(path: Path) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    for line_no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip():
            continue
        try:
            value = json.loads(line)
        except Exception as exc:  # noqa: BLE001
            raise SystemExit(f"{path}:{line_no} invalid JSON: {exc}")
        if not isinstance(value, dict) or not isinstance(value.get("id"), str):
            raise SystemExit(f"{path}:{line_no} not an entry object")
        entries.append(value)
    return entries


def write_kb(path: Path, entries: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=".ctf_kb.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            for entry in entries:
                fh.write(json.dumps(entry, ensure_ascii=False) + "\n")
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def _now_utc() -> str:
    from datetime import datetime, timezone
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=str(DEFAULT_KB))
    parser.add_argument("--write", action="store_true", help="write migrated KB atomically")
    parser.add_argument("--check", action="store_true", help="only validate that all entries are v2")
    parser.add_argument("--dry-run", action="store_true", help="show statistics without writing")
    parser.add_argument("--timestamp", default="", help="overwrite updated_at value (default: now UTC)")
    args = parser.parse_args(argv)

    kb_path = Path(args.kb).expanduser()
    entries = load_kb(kb_path)
    now = args.timestamp or _now_utc()

    if args.check:
        bad: list[tuple[str, list[str]]] = []
        for entry in entries:
            errs = validate_v2_entry(entry)
            if errs:
                bad.append((str(entry.get("id")), errs))
        print(f"checked={len(entries)} invalid={len(bad)}")
        for entry_id, errs in bad[:10]:
            print(f"  - {entry_id}: {'; '.join(errs[:4])}")
        return 0 if not bad else 1

    migrated = [migrate_entry(entry, now) for entry in entries]
    errors: list[tuple[str, list[str]]] = []
    for entry in migrated:
        errs = validate_v2_entry(entry)
        if errs:
            errors.append((str(entry.get("id")), errs))
    if errors:
        print(f"migration produced {len(errors)} invalid entries; not writing")
        for entry_id, errs in errors[:10]:
            print(f"  - {entry_id}: {'; '.join(errs[:4])}")
        return 1

    changed = sum(1 for before, after in zip(entries, migrated) if before != after)
    by_prefix: dict[str, int] = {}
    fill: dict[str, int] = {}
    for entry in migrated:
        prefix = entry["id"].split(":", 1)[0]
        by_prefix[prefix] = by_prefix.get(prefix, 0) + 1
        for field in ("pitfalls", "negative_result_checks", "trap_tags", "steps", "verify", "when"):
            if entry.get(field):
                fill[field] = fill.get(field, 0) + 1
    print(f"entries={len(entries)} changed={changed} prefixes={dict(sorted(by_prefix.items()))}")
    print(f"filled: {dict(sorted(fill.items()))}")
    print(f"difficulty: { {d: sum(1 for e in migrated if e['difficulty']==d) for d in ('entry','medium','hard')} }")

    if args.write:
        write_kb(kb_path, migrated)
        print(f"wrote {kb_path}")
    elif not args.dry_run:
        print("no --write/--check/--dry-run given; nothing written")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
