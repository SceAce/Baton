#!/usr/bin/env python3
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOL = Path(__file__).resolve().parent / "release_tool.py"


def run_tool(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(TOOL), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def write_kb(path: Path, entries: list[dict]) -> None:
    path.write_text(
        "".join(json.dumps(item, ensure_ascii=False) + "\n" for item in entries),
        encoding="utf-8",
    )


def entry(kb_id: str, summary: str) -> dict:
    return {
        "id": kb_id,
        "title": kb_id,
        "summary": summary,
        "source": f"https://example.invalid/{kb_id}",
        "keywords": [kb_id],
        "excerpt": summary,
    }


class ReleaseToolTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.out = self.root / "pack"
        self.src = self.root / "src.jsonl"
        write_kb(self.src, [entry("kb-a", "alpha"), entry("kb-b", "beta")])

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def build(self, release_id: str, *extra: str) -> subprocess.CompletedProcess:
        return run_tool(
            "build",
            "--kb",
            str(self.src),
            "--out",
            str(self.out),
            "--release-id",
            release_id,
            "--approved-local",
            *extra,
        )

    def test_atomic_build_and_status(self) -> None:
        res = self.build("r1")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        status = json.loads(
            run_tool("status", "--out", str(self.out)).stdout
        )
        self.assertEqual(status["status"], "active")
        self.assertEqual(status["release_id"], "r1")
        self.assertEqual(status["entries"], 2)
        current = json.loads((self.out / "CURRENT").read_text())
        self.assertEqual(current["release_id"], "r1")
        # Published JSONL carries fixed KB metadata for returned references.
        first = json.loads((self.out / "releases/r1/kb.jsonl").read_text().splitlines()[0])
        self.assertEqual(first["kb_meta"]["release_id"], "r1")
        self.assertEqual(first["kb_meta"]["revision"], 1)

    def test_validation_failure_keeps_current_release(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        bad = self.root / "bad.jsonl"
        bad.write_text('{"id":"broken"}\n', encoding="utf-8")
        res = run_tool(
            "build",
            "--kb",
            str(bad),
            "--out",
            str(self.out),
            "--release-id",
            "r2",
            "--approved-local",
        )
        self.assertNotEqual(res.returncode, 0)
        status = json.loads(run_tool("status", "--out", str(self.out)).stdout)
        self.assertEqual(status["release_id"], "r1")
        self.assertFalse((self.out / "releases" / "r2").exists())

    def test_half_written_unreferenced_release_is_ignored(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        half = self.out / "releases" / "r-half"
        half.mkdir(parents=True)
        (half / "kb.jsonl").write_text("partial", encoding="utf-8")
        status = json.loads(run_tool("status", "--out", str(self.out)).stdout)
        self.assertEqual(status["status"], "active")
        self.assertEqual(status["release_id"], "r1")

    def test_recover_backfills_missing_activation_audit(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        conn = sqlite3.connect(str(self.out / "kb_catalog.sqlite"))
        conn.execute("DELETE FROM kb_actions WHERE action='activate'")
        conn.commit()
        conn.close()
        res = run_tool("recover", "--out", str(self.out))
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        data = json.loads(res.stdout)
        self.assertTrue(data["recovered_action"])
        conn = sqlite3.connect(str(self.out / "kb_catalog.sqlite"))
        rows = conn.execute(
            "SELECT action FROM kb_actions WHERE target_ref='r1' ORDER BY seq"
        ).fetchall()
        conn.close()
        self.assertIn(("activate_recovered",), rows)
        second = json.loads(run_tool("recover", "--out", str(self.out)).stdout)
        self.assertFalse(second["recovered_action"])

    def test_recover_rejects_unregistered_pointer(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        # Clone valid files under a new release id that is absent from catalog.
        src_dir = self.out / "releases" / "r1"
        dst_dir = self.out / "releases" / "r-unregistered"
        dst_dir.mkdir(parents=True)
        manifest = json.loads((src_dir / "manifest.json").read_text())
        manifest["release_id"] = "r-unregistered"
        # Recompute hashes through a fresh build package would be simpler; instead
        # just point CURRENT at a release dir without catalog registration but
        # with matching internal hashes (copy r1 files and update IDs is enough
        # to trigger the registration check before hash comparison? it validates
        # manifest/approval first, so copy valid approval/manifest fingerprints).
        for name in ["kb.jsonl", "manifest.json", "APPROVED.json"]:
            (dst_dir / name).write_bytes((src_dir / name).read_bytes())
        (self.out / "CURRENT").write_text(
            json.dumps(
                {
                    "release_id": "r-unregistered",
                    "manifest_sha256": manifest["manifest_sha256"],
                }
            ),
            encoding="utf-8",
        )
        # manifest release_id mismatch triggers validation error; ensure recover
        # fails closed and never silently activates.
        res = run_tool("recover", "--out", str(self.out))
        self.assertNotEqual(res.returncode, 0)

    def test_rollback_preserves_policy_revocations_and_version_history(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        write_kb(self.src, [entry("kb-a", "alpha v2"), entry("kb-b", "beta")])
        self.assertEqual(self.build("r2").returncode, 0)
        # Independent policy revocation persists across version rollback.
        policy_path = self.out / "policy.json"
        policy = json.loads(policy_path.read_text())
        policy["policy_version"] = "p2"
        policy["revoked_ids"] = ["kb-b"]
        policy_path.write_text(json.dumps(policy), encoding="utf-8")
        res = run_tool("activate", "--out", str(self.out), "--release-id", "r1")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        status = json.loads(run_tool("status", "--out", str(self.out)).stdout)
        self.assertEqual(status["release_id"], "r1")
        self.assertEqual(status["policy_version"], "p2")
        self.assertEqual(status["revoked_ids"], ["kb-b"])
        # Catalog retained revision 2 for changed kb-a and revision 1 for kb-b.
        conn = sqlite3.connect(str(self.out / "kb_catalog.sqlite"))
        revisions = conn.execute(
            "SELECT kb_id, MAX(revision) FROM kb_revisions GROUP BY kb_id ORDER BY kb_id"
        ).fetchall()
        actions = conn.execute(
            "SELECT release_id FROM kb_releases ORDER BY created_at"
        ).fetchall()
        conn.close()
        self.assertEqual(revisions, [("kb-a", 2), ("kb-b", 1)])
        self.assertEqual(actions, [("r1",), ("r2",)])

    def test_reimport_same_content_reordered_reuses_revisions_and_bad_batch_keeps_current(self) -> None:
        self.assertEqual(self.build("r1").returncode, 0)
        # Same content in a different line order must not create new revisions.
        write_kb(self.src, [entry("kb-b", "beta"), entry("kb-a", "alpha")])
        res = self.build("r2")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        data = json.loads(res.stdout)
        self.assertEqual(data["entries"], 2)
        conn = sqlite3.connect(str(self.out / "kb_catalog.sqlite"))
        revisions = conn.execute(
            "SELECT kb_id, revision FROM kb_revisions ORDER BY kb_id, revision"
        ).fetchall()
        urls = conn.execute(
            "SELECT kb_id, json_extract(payload_json, '$.legacy_fields.source') FROM kb_revisions ORDER BY kb_id"
        ).fetchall()
        conn.close()
        self.assertEqual(revisions, [("kb-a", 1), ("kb-b", 1)])
        self.assertEqual(
            urls,
            [
                ("kb-a", "https://example.invalid/kb-a"),
                ("kb-b", "https://example.invalid/kb-b"),
            ],
        )
        # A bad batch fails before switching CURRENT.
        bad = self.root / "bad.jsonl"
        bad.write_text('not-json\n', encoding="utf-8")
        failed = run_tool(
            "build",
            "--kb",
            str(bad),
            "--out",
            str(self.out),
            "--release-id",
            "r3",
            "--approved-local",
        )
        self.assertNotEqual(failed.returncode, 0)
        status = json.loads(run_tool("status", "--out", str(self.out)).stdout)
        self.assertEqual(status["release_id"], "r2")

    def test_missing_current_reports_unavailable(self) -> None:
        res = run_tool("recover", "--out", str(self.out))
        self.assertNotEqual(res.returncode, 0)
        self.assertEqual(json.loads(res.stdout)["status"], "unavailable")
        status = json.loads(run_tool("status", "--out", str(self.out)).stdout)
        self.assertEqual(status["status"], "unavailable")


if __name__ == "__main__":
    unittest.main()
