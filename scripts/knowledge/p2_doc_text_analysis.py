#!/usr/bin/env python3
"""Measure whether schema-v2 fields fit in the current embedding doc text.

Read-only analysis used to decide whether to bump `doc_text_version` and
`max_length` for a future full re-embed. It uses the same `build_kb_text` and
tokenizer as the index, and writes a markdown report.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import statistics
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "fingerprint"))
from common import KB_TEXT_MAX_CHARS, build_kb_text  # noqa: E402

KB_TEXT_MAX_TOKENS = 320


def pct(values: list[int], q: float) -> int:
    if not values:
        return 0
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(len(ordered) * q))]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--kb", default=str(ROOT / "data" / "knowledge" / "ctf_kb.jsonl"))
    ap.add_argument("--out", default=str(ROOT / "docs" / "reports" / "p2_doc_text_v2_analysis_20261226.md"))
    ap.add_argument("--tokenizer", default=str(ROOT / "models" / "fingerprint" / "qwen3-embedding-0.6b-ctf"))
    args = ap.parse_args()
    from transformers import AutoTokenizer

    tokenizer = AutoTokenizer.from_pretrained(args.tokenizer, local_files_only=True)
    kb = Path(args.kb)
    rows = [json.loads(line) for line in kb.read_text(encoding="utf-8").splitlines() if line.strip()]
    v2_rows = [r for r in rows if r.get("pitfalls") and r.get("negative_result_checks")]

    def ntok(text: str) -> int:
        return len(tokenizer.encode(text, add_special_tokens=False))

    base_chars = [len(build_kb_text(r)) for r in rows]
    base_tokens = [ntok(build_kb_text(r)) for r in rows]
    full_tokens = []
    pitfall_only_tokens = []
    for r in v2_rows:
        base = build_kb_text(r)
        full = " ".join(
            [str(r.get("when", ""))]
            + list(r.get("steps", []))
            + list(r.get("verify", []))
            + list(r.get("pitfalls", []))
            + list(r.get("negative_result_checks", []))
            + list(r.get("trap_tags", []))
        )
        pitfalls = " ".join(list(r.get("pitfalls", [])) + list(r.get("negative_result_checks", [])))
        full_tokens.append(ntok(base + " " + full))
        pitfall_only_tokens.append(ntok(base + " " + pitfalls))

    def over(values: list[int], limit: int) -> int:
        return sum(1 for v in values if v > limit)

    lines = [
        "# P2 评估：schema v2 字段与 `build_kb_text` / `max_length` 的匹配度",
        "",
        "日期：2026-12-26｜脚本：`scripts/knowledge/p2_doc_text_analysis.py`｜只读分析，未改索引/KB。",
        "",
        f"- KB：`{kb}`，**{len(rows)}** 条，sha256 `{hashlib.sha256(kb.read_bytes()).hexdigest()}`",
        f"- 当前约定：`doc_text_version=kbtext-v1`，`max_chars={KB_TEXT_MAX_CHARS}`，`max_length={KB_TEXT_MAX_TOKENS}`；文档文本字段为 title/summary/keywords/fingerprints/excerpt/category/commands，**不含** v2 的 when/steps/verify/pitfalls/negative_result_checks/trap_tags。",
        f"- 已填充 v2 pitfalls/negative 的卡：**{len(v2_rows)}** 条（占 {len(v2_rows) / len(rows) * 100:.1f}%）。",
        "",
        "## 1. 现状（v1 文本，320 tokens / 800 字符）",
        "",
        "| 指标 | 值 |",
        "| --- | ---: |",
        f"| 文档字符数 ≥ {KB_TEXT_MAX_CHARS}（被 800 字符截断） | **{sum(1 for c in base_chars if c >= KB_TEXT_MAX_CHARS)} / {len(rows)}**（{sum(1 for c in base_chars if c >= KB_TEXT_MAX_CHARS) / len(rows) * 100:.1f}%） |",
        f"| 文档 token 数 > {KB_TEXT_MAX_TOKENS}（被 320 截断） | **{over(base_tokens, KB_TEXT_MAX_TOKENS)} / {len(rows)}**（{over(base_tokens, KB_TEXT_MAX_TOKENS) / len(rows) * 100:.1f}%） |",
        f"| 全体文档 token 中位数 / p90 / 最大 | {int(statistics.median(base_tokens))} / {pct(base_tokens, 0.9)} / {max(base_tokens)} |",
        "",
        "结论：即便只算 v1 字段，约四分之一文档已在 800 字符/320 token 处被截断；`excerpt` 与 `commands` 靠后，长卡的部分信息未进向量。",
        "",
        "## 2. 如果把 v2 字段拼入文档文本",
        "",
        "| 方案 | token 中位数 | p90 | 最大 | >320 | >512 | >640 | >768 | >1024 |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for name, vals in [
        ("当前 v1 文本（全体）", base_tokens),
        (f"v1 + 全部 v2 字段（{len(v2_rows)} 张卡）", full_tokens),
        (f"v1 + 仅 pitfalls/negative（{len(v2_rows)} 张卡）", pitfall_only_tokens),
    ]:
        lines.append(
            f"| {name} | {int(statistics.median(vals))} | {pct(vals, 0.9)} | {max(vals)} | "
            f"{over(vals, 320)} | {over(vals, 512)} | {over(vals, 640)} | {over(vals, 768)} | {over(vals, 1024)} |"
        )
    full_med = int(statistics.median(full_tokens)) if full_tokens else 0
    full_p90 = pct(full_tokens, 0.9)
    full_max = max(full_tokens) if full_tokens else 0
    pit_med = int(statistics.median(pitfall_only_tokens)) if pitfall_only_tokens else 0
    pit_p90 = pct(pitfall_only_tokens, 0.9)
    pit_max = max(pitfall_only_tokens) if pitfall_only_tokens else 0
    lines += [
        "",
        "## 3. 建议",
        "",
        f"- **不建议只把 `max_length` 从 320 提到 512/640 就宣称 v2 进向量**：即使只拼 pitfalls/negative，当前 v2 卡中位已 {pit_med} token、p90 {pit_p90}、最大 {pit_max}；全量 v2 中位 {full_med}、p90 {full_p90}、最大 {full_max}，512/640 仍会截断大部分。",
        f"- 若目标是“pitfalls/negative 可被语义检索”：`max_length >= 768`（建议 1024 留余量），并只把 pitfalls/negative（+when 可选）拼入 `build_kb_text` 尾部；`doc_text_version` bump 为 `kbtext-v2`，全量重嵌（当前 {len(rows)} 条约 30–40 分钟 CPU 编码）并重跑 old_eval/trap 回放/回归。",
        "- 若目标是“整张 v2 卡片进向量”：`max_length >= 1280`（或 1536），全量重嵌 + 重评；旧卡本轮已补全 pitfalls/negative（见 `kb_stats.json`），文本膨胀会更大；如要全量 v2 入向量建议直接按 1280–1536 评估。",
        "- 本次不改变 `build_kb_text` 与 `doc_text_version`：保留旧向量、320-token 约定与既有权重；v2 字段仍通过候选透传/`trap_candidates` 进入 Agent 上下文，不依赖向量。",
        "- 若要执行 P2：先冻结 KB → bump `KB_TEXT_VERSION` → 全量 `build_index.py` → 同步插件/安装器/evaluate 的 `doc_text_version` 断言与 meta → 重跑 old_eval（2124/最终基线）与 trap 回放 → 新 release。预估 1–1.5 小时（编码 30–35 分钟 + 评测 5 分钟 + 文档/发布 20 分钟），且会使旧索引不兼容（需保留 v1 资产回滚）。",
        "",
    ]
    Path(args.out).write_text("\n".join(lines), encoding="utf-8")
    print(f"wrote {args.out}")
    print(f"rows={len(rows)} v2={len(v2_rows)} base>320={over(base_tokens, 320)} full_med={int(statistics.median(full_tokens))} pit_med={int(statistics.median(pitfall_only_tokens))}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
