#!/usr/bin/env python3
"""Refresh KB-derived statistics/artifacts without touching ctf_kb.jsonl.

Safe alternative to rerunning build_kb.py (which reads the old 512-row
candidates cache and would overwrite the expanded KB).  Reads ctf_kb.jsonl,
recomputes all derived counters, preserves historical provenance blocks in
kb_stats.json, and updates sources_lock totals.  Also performs schema/integrity
checks and can print README replacement numbers.

Usage:
    python3 scripts/knowledge/refresh_artifacts.py --dry-run
    python3 scripts/knowledge/refresh_artifacts.py --write
    python3 scripts/knowledge/refresh_artifacts.py --check
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tempfile
from collections import Counter, defaultdict
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
KN = ROOT / "data" / "knowledge"
KB = KN / "ctf_kb.jsonl"
STATS = KN / "kb_stats.json"
LOCK = KN / "sources_lock.json"
README = KN / "README.md"
CATS = ["pwn", "web", "reverse", "crypto", "misc", "forensics", "osint", "blockchain", "ai-ml", "android"]
ALLOWED_REVIEW = {"legacy", "draft", "reviewed"}
ALLOWED_DIFF = {"entry", "medium", "hard"}
FLAG_RE = re.compile(
    r"(?i)\b(?:flag|ctf|htb|dctf|nctf|actf|awdt|ticket|hackergame|hitcon|sekai|kalmar|tsg|jqctf|r3ctf|ductf|redx|ais3|trx|zst|dasc|0ctf|tctf|n1ctf|qwb|nssctf|buu|google|defcon|pico|uiuctf|csaw|lactf)[A-Za-z0-9_-]*\{[^{}\n]{1,300}\}"
)


def now_utc() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def atomic_write_json(path: Path, obj: Any) -> None:
    fd, tmp = tempfile.mkstemp(prefix=".tmp.", suffix=".json", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(obj, fh, ensure_ascii=False, indent=2)
            fh.write("\n")
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def namespace(entry: dict[str, Any]) -> str:
    return entry["id"].split(":", 1)[0]


def compute_stats(rows: list[dict[str, Any]], old: dict[str, Any], now: str) -> dict[str, Any]:
    total = len(rows)
    by_cat = Counter(r.get("category", "") for r in rows)
    by_lang = Counter(r.get("language", "") for r in rows)
    by_ns = Counter(namespace(r) for r in rows)
    by_gen = Counter(str(r.get("generated_by", "missing")) for r in rows)
    by_lic = Counter(str(r.get("license", "missing")) for r in rows)
    by_repo: dict[str, dict[str, Any]] = {}
    for r in rows:
        repo = str(r.get("source_repo") or "missing")
        item = by_repo.setdefault(repo, {"total": 0, "generated_by": Counter(), "license": r.get("license")})
        item["total"] += 1
        item["generated_by"][str(r.get("generated_by", "missing"))] += 1
        if item.get("license") in (None, "", "see-sources") and r.get("license") not in (None, "", "see-sources"):
            item["license"] = r.get("license")
    repo_out = {}
    for repo, item in sorted(by_repo.items(), key=lambda kv: (-kv[1]["total"], kv[0])):
        out = {"total": item["total"], "license": item["license"]}
        out.update({k: v for k, v in sorted(item["generated_by"].items())})
        repo_out[repo] = out
    by_cat_detail = {}
    for cat in CATS:
        sub = [r for r in rows if r.get("category") == cat]
        detail = {"total": len(sub)}
        gen = Counter(str(r.get("generated_by", "missing")) for r in sub)
        detail.update({k: v for k, v in sorted(gen.items())})
        by_cat_detail[cat] = detail
    kws = [str(k).strip().casefold() for r in rows for k in (r.get("keywords") or []) if str(k).strip()]
    keywords_exact = {str(k).strip() for r in rows for k in (r.get("keywords") or []) if str(k).strip()}
    qualities = {
        "avg_keywords": round(sum(len(r.get("keywords") or []) for r in rows) / max(1, total), 2),
        "unique_keywords": len(set(kws)),
        "unique_keywords_casefold": len(set(kws)),
        "unique_keywords_exact": len(keywords_exact),
        "entries_with_commands": sum(1 for r in rows if r.get("commands")),
        "avg_sources": round(sum(len(r.get("sources") or []) for r in rows) / max(1, total), 2),
        "entries_with_fingerprints": sum(1 for r in rows if r.get("fingerprints")),
        "entries_with_highlights": sum(1 for r in rows if r.get("highlights")),
        "entries_with_steps": sum(1 for r in rows if r.get("steps")),
        "entries_with_verify": sum(1 for r in rows if r.get("verify")),
        "entries_with_pitfalls": sum(1 for r in rows if r.get("pitfalls")),
        "entries_with_negative_result_checks": sum(1 for r in rows if r.get("negative_result_checks")),
        "entries_with_trap_tags": sum(1 for r in rows if r.get("trap_tags")),
        "entries_with_evidence_wp": sum(1 for r in rows if r.get("evidence_wp")),
        "entries_with_sources_ge2": sum(1 for r in rows if len(r.get("sources") or []) >= 2),
    }
    cve_rows = [r for r in rows if namespace(r) == "cve"]
    tech_rows = [r for r in rows if namespace(r) == "tech"]
    wp_rows = [r for r in rows if namespace(r) == "wp"]
    v2 = {
        "schema_version_2": sum(1 for r in rows if r.get("schema_version") == 2),
        "difficulty": dict(Counter(str(r.get("difficulty", "missing")) for r in rows)),
        "review_status": dict(Counter(str(r.get("review_status", "missing")) for r in rows)),
        "tech_kind": dict(Counter(str(r.get("tech_kind", "")) for r in rows if r.get("tech_kind"))),
        "trap_cards": sum(1 for r in rows if r.get("tech_kind") == "trap"),
        "playbook_cards": sum(1 for r in rows if r.get("tech_kind") == "playbook"),
    }
    out: dict[str, Any] = dict(old)
    out.update({
        "schema_version": 2,
        "generated_at": now,
        "kb_file": "ctf_kb.jsonl",
        "kb_path_repo_relative": "data/knowledge/ctf_kb.jsonl",
        "total_entries": total,
        "by_category": {c: by_cat.get(c, 0) for c in CATS},
        "by_category_detail": by_cat_detail,
        "by_language": dict(sorted(by_lang.items())),
        "by_source_repo": repo_out,
        "by_license": dict(sorted(by_lic.items())),
        "generated_by": dict(sorted(by_gen.items())),
        "model_coverage_pct": round(100.0 * by_gen.get("local-qwen4", 0) / max(1, total), 1),
        "quality": qualities,
        "by_namespace": dict(sorted(by_ns.items())),
        "cve_by_year": dict(sorted(Counter(str(r.get("cve_id", "")).split("-")[1] if len(str(r.get("cve_id", "")).split("-")) > 1 else "unknown" for r in cve_rows).items())),
        "cve_by_component": dict(Counter(str(r.get("component", "unknown")) for r in cve_rows).most_common()),
        "tech_by_topic": dict(sorted(Counter(str(r.get("tech_topic", "general")) for r in tech_rows).items())),
        "wp_by_year": dict(sorted(Counter((str(r.get("id", "")).split(":")[1][:4] if str(r.get("id", "")).startswith("wp:") else "unknown") for r in wp_rows).items())),
        "v2_fields": v2,
    })
    # Drop stale aggregate blocks that build_kb.py used to derive from the 512 set.
    out["coverage"] = old.get("coverage", {})
    return out


def validate_rows(rows: list[dict[str, Any]]) -> tuple[list[str], dict[str, Any]]:
    errors: list[str] = []
    ids = [r.get("id") for r in rows]
    if len(ids) != len(set(ids)):
        dup = [k for k, v in Counter(ids).items() if v > 1]
        errors.append(f"duplicate ids: {dup[:5]}")
    idset = set(ids)
    flags: list[str] = []
    for r in rows:
        rid = str(r.get("id"))
        if r.get("schema_version") != 2:
            errors.append(f"{rid}: schema_version != 2")
        if r.get("category") not in CATS:
            errors.append(f"{rid}: invalid category {r.get('category')}")
        if r.get("difficulty") not in ALLOWED_DIFF:
            errors.append(f"{rid}: invalid difficulty {r.get('difficulty')}")
        if r.get("review_status") not in ALLOWED_REVIEW:
            errors.append(f"{rid}: invalid review_status {r.get('review_status')}")
        for field in ("when", "review_status", "difficulty"):
            if not isinstance(r.get(field), str) or not r[field].strip():
                errors.append(f"{rid}: {field} empty")
        for field in ("steps", "verify", "pitfalls", "negative_result_checks", "trap_tags", "evidence_wp", "sources"):
            if not isinstance(r.get(field), list):
                errors.append(f"{rid}: {field} not list")
        if not r.get("sources"):
            errors.append(f"{rid}: sources empty")
        kws = [str(k).strip().casefold() for k in (r.get("keywords") or []) if str(k).strip()]
        if len(kws) != len(set(kws)):
            errors.append(f"{rid}: duplicate keyword")
        for ev in r.get("evidence_wp") or []:
            if ev not in idset:
                errors.append(f"{rid}: evidence_wp missing target {ev}")
        if r.get("tech_kind") in {"trap", "playbook"}:
            for field in ("pitfalls", "negative_result_checks", "trap_tags"):
                if not r.get(field):
                    errors.append(f"{rid}: {r['tech_kind']} requires non-empty {field}")
        # Scan only user-facing narrative fields for leftover live flags/tickets.
        text = json.dumps({k: r.get(k) for k in ("title", "summary", "excerpt", "highlights", "steps", "pitfalls", "negative_result_checks", "when")}, ensure_ascii=False)
        hits = [
            m.group(0) for m in FLAG_RE.finditer(text)
            if not re.fullmatch(r"(?i)flag\{\.{2,}\}", m.group(0))
        ]
        if hits:
            flags.append(rid)
    return errors, {"flags": flags}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=str(KB))
    parser.add_argument("--stats", default=str(STATS))
    parser.add_argument("--lock", default=str(LOCK))
    parser.add_argument("--readme", default=str(README))
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    rows = load_jsonl(Path(args.kb))
    errors, extra = validate_rows(rows)
    stats = compute_stats(rows, json.loads(Path(args.stats).read_text(encoding="utf-8")) if Path(args.stats).exists() else {}, now_utc())
    print(json.dumps({
        "total": stats["total_entries"], "by_namespace": stats["by_namespace"],
        "by_category": stats["by_category"], "by_language": stats["by_language"],
        "generated_by": stats["generated_by"], "by_license": stats["by_license"],
        "quality": stats["quality"], "v2_fields": stats["v2_fields"],
    }, ensure_ascii=False, indent=1))
    print(f"validation: errors={len(errors)} flag_pattern_hits={len(extra['flags'])}")
    for err in errors[:20]:
        print("  -", err)
    if extra["flags"]:
        print("  flag-like:", extra["flags"][:10])
    if args.check:
        return 1 if errors else 0
    if args.write and not args.dry_run:
        atomic_write_json(Path(args.stats), stats)
        lock_path = Path(args.lock)
        if lock_path.exists():
            lock = json.loads(lock_path.read_text(encoding="utf-8"))
            lock["total_entries"] = stats["total_entries"]
            lock["generated_at"] = stats["generated_at"]
            lock["extended_sources"] = {
                "note": "WP/CVE/tech/trap 卡片来自外部公开来源，license=see-sources；仅 ctf-wiki/ctf-skills 有版本化锁。",
                "by_namespace": stats["by_namespace"],
                "by_license": stats["by_license"],
                "additional_source_repos": len(stats["by_source_repo"]) - 2,
            }
            atomic_write_json(lock_path, lock)
        print(f"wrote {args.stats} and {args.lock}")
        # Show numbers useful for README manual sync.
        print("README numbers:", json.dumps({
            "total": stats["total_entries"],
            "namespaces": stats["by_namespace"],
            "categories": stats["by_category"],
            "languages": stats["by_language"],
            "quality": stats["quality"],
            "generated_by": stats["generated_by"],
            "licenses": stats["by_license"],
        }, ensure_ascii=False))
    elif not args.dry_run:
        print("no --write/--check/--dry-run given; nothing written")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
