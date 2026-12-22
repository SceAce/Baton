#!/usr/bin/env python3
"""KB release operations: atomic build/activate, recovery and rollback.

Layout:
  <out>/kb_catalog.sqlite
  <out>/releases/<release_id>/{kb.jsonl,manifest.json,APPROVED.json}
  <out>/CURRENT
  <out>/policy.json

Version rollback (activating an older release) never rewrites policy.json;
runtime applies the current policy revocations to whichever release is active.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_release import canonical_json, init_catalog, parse_kb, sha256_bytes  # noqa: E402


def now_utc() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def read_json(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def write_atomic(path: Path, content: str) -> None:
    tmp = path.with_name(f".{path.name}.tmp-{os.getpid()}")
    tmp.write_text(content, encoding="utf-8")
    os.replace(tmp, path)


def manifest_hash(manifest: dict[str, Any]) -> str:
    body = dict(manifest)
    body.pop("manifest_sha256", None)
    return sha256_bytes(canonical_json(body).encode("utf-8"))


def release_dir_for(out: Path, release_id: str) -> Path:
    return out / "releases" / release_id


def validate_release_dir(release_dir: Path, require_approved: bool = True) -> dict[str, Any]:
    manifest_path = release_dir / "manifest.json"
    if not manifest_path.is_file():
        raise RuntimeError(f"missing manifest: {manifest_path}")
    manifest = read_json(manifest_path)
    expected_hash = manifest_hash(manifest)
    if manifest.get("manifest_sha256") != expected_hash:
        raise RuntimeError("manifest_sha256 self-check mismatch")
    if require_approved:
        approval_path = release_dir / "APPROVED.json"
        if not approval_path.is_file():
            raise RuntimeError("release is not approved: missing APPROVED.json")
        approval = read_json(approval_path)
        if (
            approval.get("release_id") != manifest.get("release_id")
            or approval.get("manifest_sha256") != expected_hash
            or not str(approval.get("approved_by", "")).strip()
        ):
            raise RuntimeError("APPROVED.json does not match manifest")
        scope = str(approval.get("approved_scope", "")).strip()
        if "local_reference" not in scope.replace(",", " ").replace(";", " ").split():
            raise RuntimeError("release approval scope does not include local_reference")
    kb_path = release_dir / str(manifest["kb_file"])
    kb_bytes = kb_path.read_bytes()
    if sha256_bytes(kb_bytes) != manifest["kb_sha256"]:
        raise RuntimeError("kb_sha256 mismatch")
    for file_entry in manifest.get("files", []):
        file_path = release_dir / str(file_entry["path"])
        if sha256_bytes(file_path.read_bytes()) != file_entry["sha256"]:
            raise RuntimeError(f"file hash mismatch: {file_entry['path']}")
    return manifest


def prepare_catalog(out: Path, catalog_id: str) -> sqlite3.Connection:
    out.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(str(out / "kb_catalog.sqlite"))
    conn.execute("PRAGMA foreign_keys = ON")
    init_catalog(conn, catalog_id, now_utc())
    conn.commit()
    return conn


def plan_entries(
    conn: sqlite3.Connection, entries: list[dict[str, Any]], catalog_id: str, release_id: str
) -> list[dict[str, Any]]:
    planned: list[dict[str, Any]] = []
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
            revision = int(row[0])
            previous_revision = None
            reused = True
        else:
            revision = 1 if row is None else int(row[0]) + 1
            previous_revision = None if row is None else int(row[0])
            reused = False
        published = dict(item)
        published["kb_meta"] = {
            "catalog_id": catalog_id,
            "release_id": release_id,
            "revision": revision,
            "content_sha256": content_sha,
        }
        planned.append(
            {
                "kb_id": kb_id,
                "payload_json": payload_json,
                "content_sha256": content_sha,
                "revision": revision,
                "previous_revision": previous_revision,
                "reused": reused,
                "published_line": canonical_json(published),
            }
        )
    return planned


def activate_impl(out: Path, release_id: str, actor: str, reason: str) -> dict[str, Any]:
    release_dir = release_dir_for(out, release_id)
    manifest = validate_release_dir(release_dir, require_approved=True)
    mh = manifest["manifest_sha256"]
    conn = sqlite3.connect(str(out / "kb_catalog.sqlite"))
    conn.execute("PRAGMA foreign_keys = ON")
    try:
        row = conn.execute(
            "SELECT manifest_sha256 FROM kb_releases WHERE release_id=?", (release_id,)
        ).fetchone()
        if row is None:
            raise RuntimeError("release is not registered in kb_catalog.sqlite")
        if row[0] != mh:
            raise RuntimeError("catalog manifest_sha256 mismatch")
        # Atomic pointer switch: readers see old or new complete pointer only.
        write_atomic(
            out / "CURRENT",
            json.dumps(
                {"release_id": release_id, "manifest_sha256": mh},
                ensure_ascii=False,
                sort_keys=True,
            )
            + "\n",
        )
        now = now_utc()
        action_id = f"{release_id}:activate:{now}"
        has_action = conn.execute(
            "SELECT 1 FROM kb_actions WHERE target_ref=? AND action='activate' LIMIT 1",
            (release_id,),
        ).fetchone()
        if has_action is None:
            conn.execute(
                "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
                (
                    action_id,
                    "release",
                    release_id,
                    "activate",
                    actor,
                    now,
                    reason,
                    canonical_json({"release_id": release_id, "manifest_sha256": mh}),
                ),
            )
            conn.commit()
    finally:
        conn.close()
    return {"activated": release_id, "manifest_sha256": mh}


def cmd_build(args: argparse.Namespace) -> int:
    kb_path = Path(args.kb)
    if not kb_path.is_file():
        raise SystemExit(f"KB not found: {kb_path}")
    entries = parse_kb(kb_path)
    out = Path(args.out)
    release_id = args.release_id or f"r-{datetime.now(timezone.utc).strftime('%Y%m%d%H%M%S')}"
    if not release_id or "/" in release_id or "\\" in release_id:
        raise SystemExit("invalid release id")
    final_dir = release_dir_for(out, release_id)
    if final_dir.exists():
        raise SystemExit(f"release already exists (immutable): {final_dir}")
    now = now_utc()
    conn = prepare_catalog(out, args.catalog_id)
    try:
        previous = conn.execute(
            "SELECT release_id FROM kb_releases ORDER BY created_at DESC, rowid DESC LIMIT 1"
        ).fetchone()
        previous_release_id = previous[0] if previous else None
        planned = plan_entries(conn, entries, args.catalog_id, release_id)
        kb_text = "".join(line["published_line"] + "\n" for line in planned)
        kb_bytes = kb_text.encode("utf-8")
        kb_sha = sha256_bytes(kb_bytes)

        staging = out / ".staging" / f"{release_id}-{os.getpid()}"
        if staging.exists():
            shutil.rmtree(staging)
        staging.mkdir(parents=True)
        manifest: dict[str, Any] = {
            "release_id": release_id,
            "catalog_id": args.catalog_id,
            "kb_file": "kb.jsonl",
            "kb_sha256": kb_sha,
            "entries_count": len(planned),
            "policy_version": args.policy_version,
            "created_at": now,
            "external_share_allowed": bool(args.allow_external),
            "previous_release_id": previous_release_id,
            "files": [{"path": "kb.jsonl", "sha256": kb_sha, "bytes": len(kb_bytes)}],
        }
        mh = manifest_hash(manifest)
        manifest["manifest_sha256"] = mh
        (staging / "kb.jsonl").write_bytes(kb_bytes)
        (staging / "manifest.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        approval = {
            "release_id": release_id,
            "manifest_sha256": mh,
            "approved_by": args.actor,
            "approved_scope": "local_reference" if args.approved_local else "pending_review",
        }
        (staging / "APPROVED.json").write_text(
            json.dumps(approval, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8"
        )
        validate_release_dir(staging, require_approved=args.approved_local)
        final_dir.parent.mkdir(parents=True, exist_ok=True)
        os.replace(staging, final_dir)
        try:
            conn.execute("BEGIN IMMEDIATE")
            imported = 0
            reused = 0
            for line in planned:
                if line["reused"]:
                    reused += 1
                    continue
                conn.execute(
                    "INSERT OR IGNORE INTO kb_entries(kb_id, entry_type, created_at, predecessors_json) VALUES (?,?,?,?)",
                    (line["kb_id"], "document_summary", now, "[]"),
                )
                conn.execute(
                    "INSERT INTO kb_revisions(kb_id, revision, payload_json, content_sha256, previous_revision, created_by, created_at) VALUES (?,?,?,?,?,?,?)",
                    (
                        line["kb_id"],
                        line["revision"],
                        line["payload_json"],
                        line["content_sha256"],
                        line["previous_revision"],
                        args.actor,
                        now,
                    ),
                )
                imported += 1
            conn.execute(
                "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
                (
                    f"{release_id}:import",
                    "release",
                    release_id,
                    "import",
                    args.actor,
                    now,
                    "build release package",
                    canonical_json(
                        {
                            "entries_total": len(planned),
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
                        "approved for local reference only; not content verification",
                        canonical_json({"allow_local": True, "content_verified": False}),
                    ),
                )
            conn.execute(
                "INSERT INTO kb_releases(release_id, manifest_json, manifest_sha256, created_at, previous_release_id) VALUES (?,?,?,?,?)",
                (release_id, canonical_json(manifest), mh, now, previous_release_id),
            )
            conn.commit()
        except Exception:
            conn.rollback()
            shutil.rmtree(final_dir, ignore_errors=True)
            raise
    finally:
        conn.close()
        staging_parent = out / ".staging" / f"{release_id}-{os.getpid()}"
        if staging_parent.exists():
            shutil.rmtree(staging_parent, ignore_errors=True)

    policy_path = out / "policy.json"
    policy = {
        "policy_version": args.policy_version,
        "revoked_ids": [],
        "external_share_allowed": bool(args.allow_external),
    }
    if policy_path.exists():
        try:
            existing = read_json(policy_path)
            if isinstance(existing.get("revoked_ids"), list):
                policy["revoked_ids"] = existing["revoked_ids"]
        except (OSError, json.JSONDecodeError):
            pass
    write_atomic(
        policy_path,
        json.dumps(policy, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
    )

    activation = None
    if args.approved_local and not args.no_activate:
        activation = activate_impl(out, release_id, args.actor, "build and activate")
    print(
        json.dumps(
            {
                "release_id": release_id,
                "catalog_id": args.catalog_id,
                "entries": len(planned),
                "kb_sha256": kb_sha,
                "manifest_sha256": mh,
                "approved": bool(args.approved_local),
                "activated": bool(activation),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def cmd_activate(args: argparse.Namespace) -> int:
    out = Path(args.out)
    result = activate_impl(out, args.release_id, args.actor, args.reason)
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


def cmd_recover(args: argparse.Namespace) -> int:
    out = Path(args.out)
    current_path = out / "CURRENT"
    if not current_path.is_file():
        print(json.dumps({"status": "unavailable", "reason": "CURRENT missing"}, ensure_ascii=False))
        return 1
    try:
        pointer = read_json(current_path)
        release_id = str(pointer.get("release_id", ""))
        if not release_id:
            raise RuntimeError("CURRENT missing release_id")
        release_dir = release_dir_for(out, release_id)
        manifest = validate_release_dir(release_dir, require_approved=True)
        if pointer.get("manifest_sha256") != manifest.get("manifest_sha256"):
            raise RuntimeError("CURRENT manifest_sha256 mismatch")
        conn = sqlite3.connect(str(out / "kb_catalog.sqlite"))
        conn.execute("PRAGMA foreign_keys = ON")
        try:
            row = conn.execute(
                "SELECT manifest_sha256 FROM kb_releases WHERE release_id=?", (release_id,)
            ).fetchone()
            if row is None:
                raise RuntimeError("CURRENT points to unregistered release (not approved)")
            if row[0] != manifest["manifest_sha256"]:
                raise RuntimeError("registered manifest hash mismatch")
            existing = conn.execute(
                "SELECT 1 FROM kb_actions WHERE target_ref=? AND action IN ('activate','activate_recovered') LIMIT 1",
                (release_id,),
            ).fetchone()
            recovered = False
            until = now_utc()
            if existing is None:
                conn.execute(
                    "INSERT INTO kb_actions(action_id, target_kind, target_ref, action, actor, at, reason, scope_json) VALUES (?,?,?,?,?,?,?,?)",
                    (
                        f"{release_id}:recover:{until}",
                        "release",
                        release_id,
                        "activate_recovered",
                        args.actor,
                        until,
                        "startup recovery: CURRENT switched before activation audit was recorded",
                        canonical_json(
                            {
                                "release_id": release_id,
                                "manifest_sha256": manifest["manifest_sha256"],
                            }
                        ),
                    ),
                )
                conn.commit()
                recovered = True
        finally:
            conn.close()
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"status": "error", "error": str(exc)}, ensure_ascii=False))
        return 1
    print(
        json.dumps(
            {
                "status": "active",
                "release_id": release_id,
                "manifest_sha256": manifest["manifest_sha256"],
                "recovered_action": recovered,
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def cmd_status(args: argparse.Namespace) -> int:
    out = Path(args.out)
    current_path = out / "CURRENT"
    if not current_path.is_file():
        print(json.dumps({"status": "unavailable", "reason": "CURRENT missing"}, ensure_ascii=False))
        return 0
    try:
        pointer = read_json(current_path)
        release_id = str(pointer.get("release_id", ""))
        manifest = validate_release_dir(release_dir_for(out, release_id), require_approved=True)
        if pointer.get("manifest_sha256") != manifest.get("manifest_sha256"):
            raise RuntimeError("CURRENT manifest_sha256 mismatch")
        policy = read_json(out / "policy.json") if (out / "policy.json").is_file() else {}
    except Exception as exc:  # noqa: BLE001
        print(json.dumps({"status": "error", "error": str(exc)}, ensure_ascii=False))
        return 0
    print(
        json.dumps(
            {
                "status": "active",
                "release_id": release_id,
                "catalog_id": manifest.get("catalog_id"),
                "entries": manifest.get("entries_count"),
                "policy_version": policy.get("policy_version"),
                "revoked_ids": policy.get("revoked_ids", []),
                "external_share_allowed": bool(manifest.get("external_share_allowed"))
                and bool(policy.get("external_share_allowed", True)),
            },
            ensure_ascii=False,
            indent=2,
        )
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="KB release operations")
    sub = parser.add_subparsers(dest="command", required=True)

    b = sub.add_parser("build", help="build immutable release package and catalog")
    b.add_argument("--kb", required=True)
    b.add_argument("--out", required=True)
    b.add_argument("--release-id", default=None)
    b.add_argument("--catalog-id", default="baton-ctf-kb")
    b.add_argument("--policy-version", default="p1")
    b.add_argument("--approved-local", action="store_true")
    b.add_argument("--allow-external", action="store_true")
    b.add_argument("--no-activate", action="store_true")
    b.add_argument("--actor", default="local-admin")
    b.set_defaults(func=cmd_build)

    a = sub.add_parser("activate", help="atomically point CURRENT at a validated release")
    a.add_argument("--out", required=True)
    a.add_argument("--release-id", required=True)
    a.add_argument("--actor", default="local-admin")
    a.add_argument("--reason", default="manual activation/rollback")
    a.set_defaults(func=cmd_activate)

    r = sub.add_parser("recover", help="verify CURRENT and backfill missing activation audit")
    r.add_argument("--out", required=True)
    r.add_argument("--actor", default="local-admin")
    r.set_defaults(func=cmd_recover)

    s = sub.add_parser("status", help="inspect active release pointer")
    s.add_argument("--out", required=True)
    s.set_defaults(func=cmd_status)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
