#!/usr/bin/env python3
"""Build an immutable KB V2 release package and the offline governance catalog.

Outputs:
  <out>/kb_catalog.sqlite              offline governance DB (4 tables + meta)
  <out>/releases/<release_id>/kb.jsonl  immutable published KB payload
  <out>/releases/<release_id>/manifest.json
  <out>/CURRENT                         active release pointer
  <out>/policy.json                     independent restriction policy

The runtime (`fingerprint.kb_path = "<out>"`) only reads the published package
and validates CURRENT/manifest/kb hashes before loading entries. Runtime never
writes the catalog. The source JSONL is copied byte-for-byte and existing IDs
are preserved; this script does not invent apply conditions or approvals.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sqlite3
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


def canonical_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_kb(path: Path) -> list[dict[str, Any]]:
    entries: list[dict[str, Any]] = []
    seen: set[str] = set()
    raw = path.read_bytes()
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise SystemExit(f"KB is not UTF-8: {exc}") from exc
    for line_no, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if not stripped:
            continue
        try:
            item = json.loads(stripped)
        except json.JSONDecodeError as exc:
            raise SystemExit(f"KB line {line_no} is not valid JSON: {exc}") from exc
        if not isinstance(item, dict):
            raise SystemExit(f"KB line {line_no} must be a JSON object")
        kb_id = str(item.get("id", "")).strip()
        title = str(item.get("title", "")).strip()
        source = str(item.get("source", "")).strip()
        keywords = item.get("keywords")
        if not kb_id or not title or not source:
            raise SystemExit(f"KB line {line_no} missing id/title/source")
        if not isinstance(keywords, list) or not keywords:
            raise SystemExit(f"KB line {line_no} missing keywords")
        if kb_id in seen:
            raise SystemExit(f"KB line {line_no} duplicate id: {kb_id}")
        seen.add(kb_id)
        entries.append(item)
    if not entries:
        raise SystemExit("KB is empty")
    return entries


def init_catalog(conn: sqlite3.Connection, catalog_id: str, now: str) -> None:
    conn.executescript(
        """
        PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS kb_meta (
          catalog_id TEXT PRIMARY KEY,
          created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS kb_entries (
          kb_id TEXT PRIMARY KEY,
          entry_type TEXT NOT NULL,
          created_at TEXT NOT NULL,
          predecessors_json TEXT NOT NULL DEFAULT '[]'
        );
        CREATE TABLE IF NOT EXISTS kb_revisions (
          kb_id TEXT NOT NULL REFERENCES kb_entries(kb_id) ON DELETE CASCADE,
          revision INTEGER NOT NULL,
          payload_json TEXT NOT NULL,
          content_sha256 TEXT NOT NULL,
          previous_revision INTEGER,
          created_by TEXT NOT NULL,
          created_at TEXT NOT NULL,
          PRIMARY KEY (kb_id, revision)
        );
        CREATE TABLE IF NOT EXISTS kb_actions (
          seq INTEGER PRIMARY KEY AUTOINCREMENT,
          action_id TEXT NOT NULL UNIQUE,
          target_kind TEXT NOT NULL,
          target_ref TEXT NOT NULL,
          action TEXT NOT NULL,
          actor TEXT NOT NULL,
          at TEXT NOT NULL,
          reason TEXT,
          scope_json TEXT NOT NULL DEFAULT '{}'
        );
        CREATE TABLE IF NOT EXISTS kb_releases (
          release_id TEXT PRIMARY KEY,
          manifest_json TEXT NOT NULL,
          manifest_sha256 TEXT NOT NULL,
          created_at TEXT NOT NULL,
          previous_release_id TEXT
        );
        """
    )
    meta = conn.execute("SELECT catalog_id FROM kb_meta LIMIT 1").fetchone()
    if meta is None:
        conn.execute(
            "INSERT INTO kb_meta(catalog_id, created_at) VALUES (?,?)",
            (catalog_id, now),
        )
    elif meta[0] != catalog_id:
        raise SystemExit(
            f"catalog_id mismatch: existing {meta[0]!r} vs requested {catalog_id!r}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Build KB V2 release package")
    parser.add_argument("--kb", required=True, help="source JSONL path")
    parser.add_argument("--out", required=True, help="output directory")
    parser.add_argument(
        "--release-id", default=None, help="release id (default: r-<timestamp>)"
    )
    parser.add_argument("--catalog-id", default="baton-ctf-kb")
    parser.add_argument("--policy-version", default="p1")
    parser.add_argument(
        "--allow-external",
        action="store_true",
        help="release manifest permits external sharing (runtime config still required)",
    )
    parser.add_argument(
        "--approved-local",
        action="store_true",
        help="record an explicit local-reference approval action for this batch",
    )
    parser.add_argument("--actor", default="local-admin")
    args = parser.parse_args()

    kb_path = Path(args.kb)
    if not kb_path.is_file():
        raise SystemExit(f"KB not found: {kb_path}")
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    release_id = args.release_id or f"r-{datetime.now(timezone.utc).strftime('%Y%m%d%H%M%S')}"
    if not release_id or "/" in release_id or "\\" in release_id:
        raise SystemExit("invalid release id")

    entries = parse_kb(kb_path)
    raw_bytes = kb_path.read_bytes()
    kb_sha = sha256_bytes(raw_bytes)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    release_dir = out / "releases" / release_id
    if release_dir.exists():
        raise SystemExit(f"release already exists (immutable): {release_dir}")
    release_dir.mkdir(parents=True)

    # Byte-for-byte immutable payload preserves entry ids and raw source fields.
    published_kb = release_dir / "kb.jsonl"
    published_kb.write_bytes(raw_bytes)

    manifest: dict[str, Any] = {
        "release_id": release_id,
        "catalog_id": args.catalog_id,
        "kb_file": "kb.jsonl",
        "kb_sha256": kb_sha,
        "entries_count": len(entries),
        "policy_version": args.policy_version,
        "created_at": now,
        "external_share_allowed": bool(args.allow_external),
        "files": [
            {
                "path": "kb.jsonl",
                "sha256": kb_sha,
                "bytes": len(raw_bytes),
            }
        ],
    }
    manifest_sha = sha256_bytes(canonical_json(manifest).encode("utf-8"))
    manifest["manifest_sha256"] = manifest_sha
    (release_dir / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )

    (release_dir / "APPROVED.json").write_text(
        json.dumps(
            {
                "release_id": release_id,
                "manifest_sha256": manifest_sha,
                "approved_by": args.actor,
                "approved_scope": "local_reference" if args.approved_local else "pending_review",
            },
            ensure_ascii=False,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )

    # Governance catalog: baseline all entries as document_summary revision 1.
    catalog_path = out / "kb_catalog.sqlite"
    db_existed = catalog_path.exists()
    conn = sqlite3.connect(str(catalog_path))
    try:
        init_catalog(conn, args.catalog_id, now)
        previous_release = conn.execute(
            "SELECT release_id FROM kb_releases ORDER BY created_at DESC, rowid DESC LIMIT 1"
        ).fetchone()
        previous_release_id = previous_release[0] if previous_release else None
        imported = 0
        reused = 0
        for item in entries:
            kb_id = str(item["id"]).strip()
            payload = {
                "entry_type": "document_summary",
                "legacy_fields": item,
                "source_conditions": {
                    "scope_status": "unknown",
                    "applies_when": None,
                    "limitations": None,
                },
                "field_origins": "unknown",
            }
            payload_json = canonical_json(payload)
            content_sha = sha256_bytes(payload_json.encode("utf-8"))
            row = conn.execute(
                "SELECT revision, content_sha256 FROM kb_revisions WHERE kb_id=? ORDER BY revision DESC LIMIT 1",
                (kb_id,),
            ).fetchone()
            if row is not None and row[1] == content_sha:
                reused += 1
                continue
            conn.execute(
                "INSERT OR IGNORE INTO kb_entries(kb_id, entry_type, created_at, predecessors_json) VALUES (?,?,?,?)",
                (kb_id, "document_summary", now, "[]"),
            )
            if row is None:
                revision = 1
                previous_revision = None
            else:
                revision = int(row[0]) + 1
                previous_revision = int(row[0])
            conn.execute(
                "INSERT INTO kb_revisions(kb_id, revision, payload_json, content_sha256, previous_revision, created_by, created_at) VALUES (?,?,?,?,?,?,?)",
                (
                    kb_id,
                    revision,
                    payload_json,
                    content_sha,
                    previous_revision,
                    args.actor,
                    now,
                ),
            )
            imported += 1
        import_action_id = f"{release_id}:import"
        conn.execute(
            "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
            (
                import_action_id,
                "release",
                release_id,
                "import",
                args.actor,
                now,
                "build release package",
                canonical_json(
                    {
                        "entries_total": len(entries),
                        "imported": imported,
                        "reused_revision": reused,
                        "kb_sha256": kb_sha,
                    }
                ),
            ),
        )
        if args.approved_local:
            conn.execute(
                "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
                (
                    f"{release_id}:approve-local",
                    "release",
                    release_id,
                    "approve_local_reference",
                    args.actor,
                    now,
                    "batch approved for local reference only; not content verification",
                    canonical_json({"allow_local": True, "content_verified": False}),
                ),
            )
        manifest_json = canonical_json(manifest)
        conn.execute(
            "INSERT INTO kb_releases(release_id, manifest_json, manifest_sha256, created_at, previous_release_id) VALUES (?,?,?,?,?)",
            (
                release_id,
                manifest_json,
                manifest_sha,
                now,
                previous_release_id,
            ),
        )
        conn.execute(
            "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
            (
                f"{release_id}:release",
                "release",
                release_id,
                "publish",
                args.actor,
                now,
                "write immutable release package",
                canonical_json({"release_id": release_id, "manifest_sha256": manifest_sha}),
            ),
        )
        conn.commit()
    finally:
        conn.close()

    (out / "CURRENT").write_text(
        json.dumps(
            {"release_id": release_id, "manifest_sha256": manifest_sha},
            ensure_ascii=False,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    policy_path = out / "policy.json"
    policy = {
        "policy_version": args.policy_version,
        "revoked_ids": [],
        "external_share_allowed": bool(args.allow_external),
    }
    if policy_path.exists():
        try:
            existing = json.loads(policy_path.read_text(encoding="utf-8"))
            if isinstance(existing.get("revoked_ids"), list):
                policy["revoked_ids"] = existing["revoked_ids"]
        except (OSError, json.JSONDecodeError):
            pass
    policy_path.write_text(
        json.dumps(policy, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )

    print(
        json.dumps(
            {
                "release_id": release_id,
                "catalog_id": args.catalog_id,
                "release_dir": str(release_dir),
                "entries": len(entries),
                "imported": imported,
                "reused": reused,
                "kb_sha256": kb_sha,
                "manifest_sha256": manifest_sha,
                "catalog": str(catalog_path),
                "catalog_existed": db_existed,
                "external_share_allowed": bool(args.allow_external),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
