#!/usr/bin/env python3
"""Unit tests for KB schema-v2 migration/import/refresh helpers (no qwen4)."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "knowledge"))
sys.path.insert(0, str(ROOT / "scripts" / "fingerprint"))

import import_cards  # noqa: E402
import migrate_kb_v2 as m  # noqa: E402
import refresh_artifacts as ra  # noqa: E402
from common import build_kb_text  # noqa: E402


def legacy_tech() -> dict:
    return {
        "id": "tech:demo-card",
        "title": "Demo 技术卡",
        "summary": "演示摘要：用于验证迁移不会改动用于嵌入的文本。",
        "source": "https://example.invalid/demo",
        "keywords": ["demo", "测试"],
        "excerpt": "演示摘录。",
        "sources": [],
        "category": "misc",
        "tags": ["tech"],
        "language": "zh",
        "commands": ["echo demo"],
        "fingerprints": ["demo 指纹"],
        "highlights": [],
    }


def legacy_wp() -> dict:
    return {
        "id": "wp:2024-demo-Task-deadbeef",
        "title": "Demo WP",
        "summary": "演示 WP 摘要：从入口到利用的流程。",
        "source": "https://github.com/example/repo/blob/main/README.md",
        "keywords": ["demo", "wp"],
        "excerpt": "演示 WP 摘录。",
        "sources": [{"title": "WP", "url": "https://github.com/example/repo/blob/main/README.md"}],
        "category": "web",
        "tags": ["2024", "demo"],
        "language": "zh",
        "commands": [],
        "fingerprints": ["demo wp"],
        "highlights": ["要点一", "要点二"],
        "wp_url": "https://github.com/example/repo/blob/main/README.md",
        "wp_event": "Demo 2024",
        "wp_challenge": "Task",
    }


class KbV2Tests(unittest.TestCase):
    def test_migration_is_idempotent_and_preserves_embedding_text(self) -> None:
        entries = [legacy_tech(), legacy_wp()]
        before = [build_kb_text(e) for e in entries]
        once = [m.migrate_entry(e, "2026-12-26T00:00:00Z") for e in entries]
        twice = [m.migrate_entry(e, "2026-12-26T00:00:00Z") for e in once]
        self.assertEqual(once, twice)
        self.assertEqual([build_kb_text(e) for e in once], before)
        for e in once:
            self.assertEqual(m.validate_v2_entry(e), [])
            self.assertEqual(e["schema_version"], 2)
            self.assertTrue(e["when"])
            self.assertTrue(e["sources"])
            self.assertIn(e["difficulty"], {"entry", "medium", "hard"})
        self.assertEqual(once[0]["generated_by"], "local-qwen4")
        self.assertEqual(once[1]["evidence_wp"], [legacy_wp()["id"]])

    def test_import_requires_sources_and_unique_ids(self) -> None:
        card = m.migrate_entry(legacy_tech(), "2026-12-26T00:00:00Z")
        errors = import_cards.validate_card(card, set(), replace=False)
        self.assertTrue(any("sources" in e for e in errors))
        card["sources"] = [
            {"title": "a", "url": "https://example.invalid/a"},
            {"title": "b", "url": "https://example.invalid/b"},
        ]
        card["id"] = "tech:new-card"
        self.assertEqual(import_cards.validate_card(card, set(), replace=False), [])
        self.assertTrue(any("duplicate" in e for e in import_cards.validate_card(card, {card["id"]}, replace=False)))
        self.assertEqual(import_cards.validate_card(card, {card["id"]}, replace=True), [])

    def test_trap_card_requires_pitfalls_and_negative_checks(self) -> None:
        card = m.migrate_entry(legacy_tech(), "2026-12-26T00:00:00Z")
        card.update({
            "id": "tech:trap-demo",
            "tech_kind": "trap",
            "review_status": "reviewed",
            "sources": [{"title": "a", "url": "https://example.invalid/a"}, {"title": "b", "url": "https://example.invalid/b"}],
        })
        errors, _ = ra.validate_rows([card])
        self.assertTrue(any("requires non-empty pitfalls" in e for e in errors))
        card.update({
            "pitfalls": ["坑一"],
            "negative_result_checks": ["复核一"],
            "trap_tags": ["soft-404"],
        })
        errors, extra = ra.validate_rows([card])
        self.assertEqual(errors, [])
        self.assertEqual(extra["flags"], [])

    def test_refresh_validation_catches_missing_evidence(self) -> None:
        card = m.migrate_entry(legacy_tech(), "2026-12-26T00:00:00Z")
        card["sources"] = [{"title": "a", "url": "https://example.invalid/a"}, {"title": "b", "url": "https://example.invalid/b"}]
        card["evidence_wp"] = ["wp:does-not-exist"]
        errors, _ = ra.validate_rows([card])
        self.assertTrue(any("evidence_wp" in e for e in errors))

    def test_refresh_validation_ignores_placeholder_flag(self) -> None:
        card = m.migrate_entry(legacy_tech(), "2026-12-26T00:00:00Z")
        card["sources"] = [{"title": "a", "url": "https://example.invalid/a"}, {"title": "b", "url": "https://example.invalid/b"}]
        card["excerpt"] = "输出格式为 flag{...}，不要填入真实值。"
        errors, extra = ra.validate_rows([card])
        self.assertEqual(errors, [])
        self.assertEqual(extra["flags"], [])


if __name__ == "__main__":
    unittest.main()
