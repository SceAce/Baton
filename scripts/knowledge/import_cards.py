#!/usr/bin/env python3
"""Validate and merge a JSONL batch of v2 KB cards into ctf_kb.jsonl.

New cards are appended at the end (so incremental embedding can append new
vectors in KB order).  Existing ids are rejected unless --replace is given.

Usage:
    python3 scripts/knowledge/import_cards.py --cards docs/reports/cards/trap_cards_20261226.jsonl --dry-run
    python3 scripts/knowledge/import_cards.py --cards docs/reports/cards/trap_cards_20261226.jsonl --write
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_KB = ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
sys.path.insert(0, str(ROOT / "scripts" / "knowledge"))
from migrate_kb_v2 import (  # noqa: E402
    ALLOWED_DIFFICULTY,
    ALLOWED_REVIEW,
    LIST_FIELDS,
    REQUIRED_STR,
    SCHEMA_VERSION,
    load_kb,
    validate_v2_entry,
    write_kb,
)


def validate_card(entry: dict[str, Any], kb_ids: set[str], replace: bool) -> list[str]:
    errors = validate_v2_entry(entry)
    if not isinstance(entry.get("id"), str) or not entry["id"].strip():
        return ["id missing"]
    if entry["id"] in kb_ids and not replace:
        errors.append(f"duplicate id: {entry['id']}")
    if len(entry.get("keywords", [])) > 20:
        errors.append("keywords > 20")
    if len(entry.get("fingerprints", [])) > 12:
        errors.append("fingerprints > 12")
    if len(entry.get("sources", [])) < 2:
        errors.append("new cards require >= 2 sources")
    if entry.get("schema_version") != SCHEMA_VERSION:
        errors.append("schema_version must be 2")
    for field in ("when", "difficulty", "review_status"):
        if not isinstance(entry.get(field), str) or not entry[field].strip():
            errors.append(f"{field} missing/empty")
    if entry.get("difficulty") not in ALLOWED_DIFFICULTY:
        errors.append("invalid difficulty")
    if entry.get("review_status") not in ALLOWED_REVIEW:
        errors.append("invalid review_status")
    for field in LIST_FIELDS:
        if not isinstance(entry.get(field), list):
            errors.append(f"{field} must be list")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cards", required=True, help="JSONL/JSON array file with new cards")
    parser.add_argument("--kb", default=str(DEFAULT_KB))
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--replace", action="store_true", help="replace existing ids in place")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)

    cards_path = Path(args.cards).expanduser()
    raw = cards_path.read_text(encoding="utf-8").strip()
    if raw.startswith("["):
        cards = json.loads(raw)
    else:
        cards = [json.loads(line) for line in raw.splitlines() if line.strip()]
    kb_path = Path(args.kb).expanduser()
    rows = load_kb(kb_path)
    by_id = {row["id"]: i for i, row in enumerate(rows)}

    errors: list[tuple[str, list[str]]] = []
    for card in cards:
        errs = validate_card(card, set(by_id), args.replace)
        if errs:
            errors.append((str(card.get("id")), errs))
    if errors:
        print(f"invalid cards: {len(errors)}")
        for cid, errs in errors[:20]:
            print(f"  - {cid}: {'; '.join(errs[:6])}")
        return 1

    added = replaced = 0
    for card in cards:
        cid = card["id"]
        # Clean duplicate evidence/source links from model-assisted cards.
        if isinstance(card.get("evidence_wp"), list):
            card["evidence_wp"] = list(dict.fromkeys(card["evidence_wp"]))
        if isinstance(card.get("sources"), list):
            seen_urls: set[str] = set()
            unique_sources = []
            for src in card["sources"]:
                url = src.get("url") if isinstance(src, dict) else None
                if isinstance(url, str) and url not in seen_urls:
                    seen_urls.add(url)
                    unique_sources.append(src)
            card["sources"] = unique_sources
        if cid in by_id:
            rows[by_id[cid]] = card
            replaced += 1
        else:
            by_id[cid] = len(rows)
            rows.append(card)
            added += 1
    print(f"cards={len(cards)} added={added} replaced={replaced} total={len(rows)}")
    if args.write and not args.dry_run:
        write_kb(kb_path, rows)
        print(f"wrote {kb_path}")
    else:
        print("dry-run: nothing written")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
