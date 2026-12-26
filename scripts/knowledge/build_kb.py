#!/usr/bin/env python3
"""Merge candidates + Qwen enrichment checkpoint into the final knowledge base.

Outputs (in data/knowledge/ by default):
  * ctf_kb.jsonl       - UTF-8 JSONL, Baton-compatible + extended fields
  * kb_stats.json      - counts, coverage, generation metadata, eval summary
  * sources_lock.json  - source repos / resolved commits / licenses
  * README.md          - sources, attribution, license, stats, reproduction, disclaimer

Entries without a valid model result fall back to deterministic programmatic
fields (`generated_by: "script"`), so the build never depends on the model
being online. Existing `data/knowledge.jsonl` is never touched.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter
from pathlib import Path
from typing import Any

import kb_common as k

try:
    from qwen_enrich import PROMPT_VERSION, ENHANCE_VERSION
except Exception:  # noqa: BLE001 - allow offline build even if enrich module changes
    PROMPT_VERSION = "kb-enrich-v1"
    ENHANCE_VERSION = "local-qwen4-v1"

GENERIC_KEYWORDS = set(k.ALLOWED_CATEGORIES) | {
    "ai", "ml", "ctf", "ctfs", "challenge", "challenges", "problem", "problems",
    "file", "files", "security", "tool", "tools", "guide", "guides", "reference",
    "references", "skill", "skills", "wiki", "miscellaneous", "binary", "challenge",
}


def merge_keywords(model_keywords: Any, script_keywords: list[str], default_category: str) -> list[str]:
    raw: list[Any] = []
    if isinstance(model_keywords, list):
        raw.extend(model_keywords)
    raw.extend(script_keywords or [])
    out: list[str] = []
    seen: set[str] = set()
    for item in raw:
        kw = k.clean_text(item, max_len=60).strip("\"'`“”‘’")
        if len(kw) < 2:
            continue
        low = kw.casefold()
        if low in GENERIC_KEYWORDS:
            continue
        if re.fullmatch(r"[\W_]+", kw):
            continue
        if ":" in kw or "：" in kw or '"' in kw or "'" in kw:
            continue
        if k.count_cjk(kw) >= 2 and not k._is_clean_cjk_term(kw):
            continue
        if k._HEX_NOISE_RE.match(kw) and len(kw) > 14:
            continue
        if low in seen:
            continue
        seen.add(low)
        out.append(kw)
        if len(out) >= 28:
            break
    if not out:
        out = k.clean_list(script_keywords, max_items=12, max_len=60, min_len=2) or [default_category or "ctf"]
    return out


def merge_list(
    model_items: Any,
    script_items: list[str],
    *,
    max_items: int,
    max_len: int,
    min_len: int = 2,
    split_strings: bool = False,
) -> list[str]:
    values: list[Any] = []
    if isinstance(model_items, list):
        values.extend(model_items)
    elif isinstance(model_items, str):
        values.append(model_items)
    values.extend(script_items or [])
    return k.clean_list(
        values,
        max_items=max_items,
        max_len=max_len,
        min_len=min_len,
        split_strings=split_strings,
    )


def build_entry(
    candidate: dict[str, Any],
    rec: dict[str, Any] | None,
    *,
    prompt_version: str,
    build_time: str,
) -> tuple[dict[str, Any], str]:
    """Return (entry, status) where status is model|fallback_missing|fallback_failed|script_only."""
    model_ok = bool(
        rec
        and rec.get("ok")
        and rec.get("kind") == "entry"
        and rec.get("prompt_version") == prompt_version
        and rec.get("content_hash") == candidate.get("content_hash")
        and isinstance(rec.get("data"), dict)
    )
    model_data = rec.get("data") if model_ok else None
    if model_ok:
        status = "model"
    elif candidate.get("model_target"):
        status = "fallback_failed" if (rec and not rec.get("ok")) else "fallback_missing"
    else:
        status = "script_only"

    default_category = candidate["default_category"]
    title_hint = k.clean_text(candidate["title_hint"], max_len=100) or "Untitled"
    summary_script = k.clean_text(candidate["summary_script"], max_len=280) or candidate.get("excerpt", "")[:280]
    excerpt = k.clean_text(candidate["excerpt"], max_len=420) or summary_script or title_hint

    if model_data:
        title = k.clean_text(model_data.get("title"), max_len=100) or title_hint
        summary = k.clean_text(model_data.get("summary"), max_len=420) or summary_script
        keywords = merge_keywords(model_data.get("keywords"), candidate.get("keywords_script", []), default_category)
        tags = merge_list(model_data.get("tags"), candidate.get("tags_script", []), max_items=10, max_len=40, min_len=2)
        commands = merge_list(model_data.get("commands"), candidate.get("commands", []), max_items=12, max_len=240, min_len=2)
        fingerprints = merge_list(model_data.get("fingerprints"), candidate.get("fingerprints_script", []), max_items=14, max_len=100, min_len=2)
        highlights = merge_list(model_data.get("highlights"), candidate.get("highlights_script", []), max_items=5, max_len=200, min_len=4)
        category = k.resolve_category(default_category, model_data.get("category"))
        generated_by = "local-qwen4"
    else:
        title = title_hint
        summary = summary_script
        keywords = merge_keywords([], candidate.get("keywords_script", []), default_category)
        tags = merge_list([], candidate.get("tags_script", []), max_items=8, max_len=40, min_len=2)
        commands = merge_list([], candidate.get("commands", []), max_items=10, max_len=240, min_len=2)
        fingerprints = merge_list([], candidate.get("fingerprints_script", []), max_items=10, max_len=100, min_len=2)
        highlights = merge_list([], candidate.get("highlights_script", []), max_items=4, max_len=200, min_len=4)
        category = default_category
        generated_by = "script"

    if not title:
        title = title_hint
    if not summary:
        summary = excerpt[:280] or title
    if not tags:
        tags = [category, candidate["repo_key"]]
    if not fingerprints:
        fingerprints = [title] + keywords[:5]
    if not highlights:
        highlights = [excerpt[:160]] if excerpt else [summary[:160]]

    # Deduplicate sources by URL and ensure the canonical source is first.
    sources: list[dict[str, str]] = []
    seen_urls: set[str] = set()
    primary_source = candidate["source"]
    source_items = list(candidate.get("sources", []))
    # Make sure primary source exists in sources list.
    if not any(isinstance(s, dict) and s.get("url") == primary_source for s in source_items):
        source_items.insert(0, {"title": "主来源", "url": primary_source})
    for item in source_items:
        if not isinstance(item, dict):
            continue
        url = str(item.get("url") or "").strip()
        if not url.startswith(("https://", "http://")):
            continue
        if url in seen_urls:
            continue
        seen_urls.add(url)
        stitle = k.clean_text(item.get("title") or url, max_len=140) or url
        sources.append({"title": stitle, "url": url})
    if not sources:
        sources = [{"title": "主来源", "url": primary_source}]

    entry: dict[str, Any] = {
        "id": candidate["id"],
        "title": title,
        "summary": summary,
        "source": primary_source,
        "keywords": keywords,
        "excerpt": excerpt,
        "sources": sources,
        "category": category,
        "tags": tags,
        "language": candidate.get("language") or "en",
        "commands": commands,
        "source_repo": candidate["source_repo"],
        "source_path": candidate["source_path"],
        "license": candidate["license"],
        "generated_by": generated_by,
        "updated_at": build_time,
        "source_commit": candidate["source_commit"],
        "fingerprints": fingerprints,
        "highlights": highlights,
        "schema_version": k.KB_SCHEMA_VERSION,
        "difficulty": "hard" if category in ("pwn", "reverse") and "final" in source_repo.lower() else "medium",
        "when": (summary or excerpt or title)[:160],
        "steps": highlights[:5],
        "verify": commands[:2],
        "pitfalls": [],
        "negative_result_checks": [],
        "trap_tags": [],
        "evidence_wp": [],
        "review_status": "draft",
    }
    # Belt-and-braces: clean all string/list values once more.
    entry = sanitize_entry(entry)
    return entry, status


def sanitize_entry(entry: dict[str, Any]) -> dict[str, Any]:
    out = dict(entry)
    for field in ("id", "title", "summary", "source", "excerpt", "category", "language",
                  "source_repo", "source_path", "license", "generated_by", "updated_at", "source_commit"):
        out[field] = k.clean_text(out.get(field), max_len=500)
    out["keywords"] = k.clean_list(out.get("keywords"), max_items=30, max_len=60, min_len=2)
    out["tags"] = k.clean_list(out.get("tags"), max_items=10, max_len=40, min_len=2)
    out["commands"] = k.clean_list(out.get("commands"), max_items=12, max_len=240, min_len=2)
    out["fingerprints"] = k.clean_list(out.get("fingerprints"), max_items=14, max_len=100, min_len=2)
    out["highlights"] = k.clean_list(out.get("highlights"), max_items=5, max_len=200, min_len=4)
    out["schema_version"] = k.KB_SCHEMA_VERSION
    for field in ("when", "difficulty", "review_status"):
        out[field] = k.clean_text(out.get(field), max_len=160)
    out["difficulty"] = out["difficulty"].lower() if out["difficulty"] else "medium"
    if out["difficulty"] not in k.ALLOWED_DIFFICULTIES:
        out["difficulty"] = "medium"
    out["review_status"] = out["review_status"].lower() if out["review_status"] else "draft"
    if out["review_status"] not in k.ALLOWED_REVIEW_STATUSES:
        out["review_status"] = "draft"
    out["steps"] = k.clean_list(out.get("steps"), max_items=10, max_len=300, min_len=2)
    out["verify"] = k.clean_list(out.get("verify"), max_items=6, max_len=300, min_len=2)
    out["pitfalls"] = k.clean_list(out.get("pitfalls"), max_items=8, max_len=300, min_len=2)
    out["negative_result_checks"] = k.clean_list(out.get("negative_result_checks"), max_items=8, max_len=300, min_len=2)
    out["trap_tags"] = k.clean_list(out.get("trap_tags"), max_items=12, max_len=80, min_len=1)
    out["evidence_wp"] = k.clean_list(out.get("evidence_wp"), max_items=12, max_len=200, min_len=1)
    clean_sources: list[dict[str, str]] = []
    seen: set[str] = set()
    for item in out.get("sources", []):
        if not isinstance(item, dict):
            continue
        url = k.clean_text(item.get("url"), max_len=500)
        if not url.startswith(("https://", "http://")) or url in seen:
            continue
        seen.add(url)
        clean_sources.append({"title": k.clean_text(item.get("title") or url, max_len=140) or url, "url": url})
    out["sources"] = clean_sources
    if out["source"] not in seen:
        out["source"] = out["source"] if out["source"].startswith("https://") else (clean_sources[0]["url"] if clean_sources else out["source"])
    return out


def build_category_overviews_script(entries: list[dict[str, Any]]) -> dict[str, Any]:
    """Fallback deterministic overviews when the model overview file is absent."""
    out: dict[str, Any] = {}
    for cat in k.ALLOWED_CATEGORIES:
        items = [e for e in entries if e.get("category") == cat]
        if not items:
            continue
        kw_counter: Counter = Counter()
        for e in items:
            for kw in e.get("keywords", []):
                kw_counter[kw] += 1
        out[cat] = {
            "overview": f"{k.CATEGORY_LABELS_ZH.get(cat, cat)}：共 {len(items)} 条知识条目，"
                        f"覆盖 {', '.join(kw for kw, _ in kw_counter.most_common(8))}。",
            "key_topics": [kw for kw, _ in kw_counter.most_common(8)],
            "common_material_traits": [],
            "entry_count": len(items),
            "generated_by": "script",
        }
    return out


def summarize_eval(eval_path: Path, kb_ids: set[str]) -> dict[str, Any] | None:
    if not eval_path.exists():
        return None
    records, corrupt = k.iter_jsonl_lenient(eval_path)
    if not records and corrupt:
        return {"present": True, "total": 0, "corrupt_lines": corrupt}
    splits = Counter(r.get("split") for r in records)
    languages = Counter(r.get("language") for r in records)
    categories = Counter(r.get("category") for r in records)
    generated_by = Counter(r.get("generated_by") for r in records)
    targets = {r.get("target_kb_id") for r in records if r.get("target_kb_id")}
    missing_targets = sorted(t for t in targets if t not in kb_ids)
    leak_warnings = sum(1 for r in records if r.get("title_leak_warning"))
    return {
        "present": True,
        "file": eval_path.name,
        "total": len(records),
        "corrupt_lines": corrupt,
        "by_split": dict(sorted(splits.items())),
        "by_language": dict(sorted(languages.items())),
        "by_category": dict(sorted(categories.items())),
        "by_generated_by": dict(sorted(generated_by.items())),
        "unique_target_kb_ids": len(targets),
        "missing_target_kb_ids": len(missing_targets),
        "missing_target_samples": missing_targets[:5],
        "title_leak_warning_count": leak_warnings,
    }


def _fmt_table(headers: list[str], rows: list[list[Any]]) -> str:
    lines = ["| " + " | ".join(headers) + " |", "| " + " | ".join(["---"] * len(headers)) + " |"]
    for row in rows:
        lines.append("| " + " | ".join(str(c) for c in row) + " |")
    return "\n".join(lines)


def render_readme(
    stats: dict[str, Any],
    lock: dict[str, Any],
    entries: list[dict[str, Any]],
    out_dir: Path,
) -> str:
    total = stats["total_entries"]
    by_cat = stats["by_category"]
    detail = stats["by_category_detail"]
    by_lang = stats["by_language"]
    by_repo = stats["by_source_repo"]
    gen = stats["generated_by"]
    wiki_cov = stats["coverage"]["ctf_wiki"]
    skills_cov = stats["coverage"]["ctf_skills"]
    skipped_total = sum(v for v in wiki_cov.get("skipped", {}).values() if isinstance(v, int))
    skipped_detail = "、".join(f"{k_}={v}" for k_, v in wiki_cov.get("skipped", {}).items())
    enr = stats.get("model_enrichment", {})
    eval_stats = stats.get("eval_queries")

    cat_rows = []
    for cat in k.ALLOWED_CATEGORIES:
        if cat not in by_cat:
            continue
        d = detail[cat]
        cat_rows.append([
            f"`{cat}`",
            k.CATEGORY_LABELS_ZH.get(cat, cat),
            d["total"],
            d["local-qwen4"],
            d["script"],
        ])
    cat_table = _fmt_table(["类别", "说明", "条目数", "Qwen4 摘要", "脚本抽取"], cat_rows)
    lang_table = _fmt_table(
        ["language", "条目数"],
        [[f"`{lang}`", count] for lang, count in sorted(by_lang.items())],
    )
    repo_table = _fmt_table(
        ["来源仓库", "条目数", "Qwen4 摘要", "脚本抽取", "许可证"],
        [
            [f"`{repo}`", by_repo[repo]["total"], by_repo[repo]["local-qwen4"], by_repo[repo]["script"],
             k.SOURCE_SPECS["ctf-wiki" if "CTF-Wiki" in repo else "ctf-skills"]["license"]]
            for repo in sorted(by_repo)
        ],
    )

    source_rows = []
    for key in ("ctf-wiki", "ctf-skills"):
        info = lock["sources"][key]
        cov = wiki_cov if key == "ctf-wiki" else skills_cov
        if key == "ctf-wiki":
            coverage = (
                f"`docs/zh/docs/**/*.md` {cov['ingested_md']}/{cov['total_md_in_docs_zh']} 条纳入；"
                f"跳过 {skipped_total} 篇（{skipped_detail}）；`docs/zh-tw` 翻译重复未检出；`docs/en` 未纳入"
            )
        else:
            coverage = (
                f"{cov['content_md_ingested']} 个 Markdown（SKILL.md {cov['skill_md_ingested']}、"
                f"references {cov['references_ingested']}，含 pwnable.tw {cov['pwnable_tw_writeups_ingested']} 篇）+ "
                f"{cov['scripts_ingested']} 个脚本；全部 SKILL.md 与 references 均已覆盖"
            )
        source_rows.append([
            f"[{info['repo']}]({info['url']})",
            f"`{info['commit']}` ({info.get('commit_date', '')[:10]})",
            info["license"],
            coverage,
        ])
    source_table = _fmt_table(["来源", "锁定提交", "许可证", "覆盖情况"], source_rows)

    # Category overviews.
    overviews = stats.get("category_overviews") or {}
    overview_lines: list[str] = []
    for cat in k.ALLOWED_CATEGORIES:
        ov = overviews.get(cat)
        if not ov:
            continue
        overview_lines.append(f"### `{cat}` — {k.CATEGORY_LABELS_ZH.get(cat, cat)}")
        overview_lines.append("")
        overview_lines.append(ov.get("overview", ""))
        if ov.get("key_topics"):
            overview_lines.append("")
            overview_lines.append("关键主题：" + "、".join(f"`{x}`" for x in ov["key_topics"][:10]))
        if ov.get("common_material_traits"):
            overview_lines.append("")
            overview_lines.append("常见材料指纹：" + "；".join(ov["common_material_traits"][:8]))
        overview_lines.append("")
        overview_lines.append(f"_来源条目数：{ov.get('entry_count', by_cat.get(cat, 0))}；概述生成：{ov.get('generated_by', 'script')}_")
        overview_lines.append("")
    overview_text = "\n".join(overview_lines).strip() or "（尚未生成分类概述；运行 build_overviews.py 后重建。）"

    sample_entry = entries[0] if entries else {}
    sample_json = json.dumps(
        {
            "id": "ctfwiki:example/topic",
            "title": "示例条目（仅字段演示）",
            "summary": "一句话摘要。",
            "source": "https://ctf-wiki.org/example/topic/",
            "keywords": ["keyword1", "keyword2"],
            "excerpt": "原文摘录或要点。",
            "sources": [{"title": "CTF-Wiki 中文文档", "url": "https://ctf-wiki.org/example/topic/"}],
            "category": "pwn",
            "tags": ["pwn", "ctf-wiki"],
            "language": "zh",
            "commands": ["checksec --file=chall"],
            "source_repo": "CTF-Wiki/CTF-Wiki",
            "source_path": "docs/zh/docs/example/topic.md",
            "license": "CC-BY-NC-SA-4.0",
            "generated_by": "local-qwen4",
            "updated_at": stats["generated_at"],
            "source_commit": lock["sources"]["ctf-wiki"]["commit"],
            "fingerprints": ["示例材料指纹短语"],
            "highlights": ["示例要点"],
        },
        ensure_ascii=False,
        indent=2,
    )

    eval_section = "尚未生成 `eval_queries.jsonl`。"
    if eval_stats and eval_stats.get("total"):
        eval_section = (
            f"当前已生成 **{eval_stats['total']}** 条合成评测查询，覆盖 "
            f"**{eval_stats['unique_target_kb_ids']}** 个目标条目；"
            f"split 分布：{', '.join(f'{s}={c}' for s, c in eval_stats['by_split'].items())}；"
            f"语言分布：{', '.join(f'{s}={c}' for s, c in eval_stats['by_language'].items())}；"
            f"生成方式：{', '.join(f'{s}={c}' for s, c in eval_stats['by_generated_by'].items())}。"
        )

    enr_section = "本次构建未运行本地模型，全部条目使用脚本抽取字段。"
    if enr:
        enr_section = (
            f"- 模型：`{enr.get('model', 'qwen4')}`（本地 OpenAI 兼容端点 `{enr.get('base_url', '')}`，"
            f"`reasoning_effort=none`，并发 {enr.get('workers', '?')}，`{ENHANCE_VERSION}` / `{PROMPT_VERSION}`）。\n"
            f"- 本次 enrichment：处理 {enr.get('processed_now', 0)} 个条目，成功 {enr.get('newly_ok', 0)}，"
            f"失败 {enr.get('newly_failed', 0)}；长文分块摘要 chunk 成功 {enr.get('chunks_ok', 0)} / "
            f"失败 {enr.get('chunks_failed', 0)}；检查点复用 {enr.get('cached_ok_at_start', 0)} 条。\n"
            f"- 本次耗时 {enr.get('duration_s', 0)} 秒；token 用量（成功调用）：prompt={enr.get('prompt_tokens', 0)}, "
            f"completion={enr.get('completion_tokens', 0)}, reasoning={enr.get('reasoning_tokens', 0)}。\n"
            f"- 检查点累计：条目成功 {enr.get('checkpoint_entries_ok_total', 0)}、失败 "
            f"{enr.get('checkpoint_entries_failed_total', 0)}；分块成功 {enr.get('checkpoint_chunks_ok_total', 0)}、"
            f"失败 {enr.get('checkpoint_chunks_failed_total', 0)}；损坏行恢复 "
            f"{enr.get('checkpoint_corrupt_lines_recovered', 0)}。"
        )

    model_select = stats["coverage"].get("model_targets", {})
    skills_model_selected = model_select.get("by_repo", {}).get("ctf-skills", 0)
    wiki_model_selected = model_select.get("by_repo", {}).get("ctf-wiki", 0)
    text = f"""# Baton CTF 知识库

> 生成时间：{stats['generated_at']} ｜ 版本化来源清单见 [`sources_lock.json`](./sources_lock.json) ｜ 统计见 [`kb_stats.json`](./kb_stats.json)

本目录是 Baton 的离线 CTF 知识库，由公开的 CTF-Wiki 中文文档与 ljagiello/ctf-skills 技能库经“结构化脚本抽取 + 本地 Qwen4 摘要/分类/关键词/材料指纹增强”构建而成。它面向后续的本地材料指纹匹配与 0.6B embedding 检索/训练实验；**不修改**仓库根目录下既有的 `data/knowledge.jsonl`（16 条旧知识库，现有测试与本地匹配器依赖）。

## 概览

- **条目总数**：{total}
- **来源**：CTF-Wiki/CTF-Wiki（{by_repo.get('CTF-Wiki/CTF-Wiki', {}).get('total', 0)} 条，中文为主） + ljagiello/ctf-skills（{by_repo.get('ljagiello/ctf-skills', {}).get('total', 0)} 条，英文技能/参考）
- **生成方式**：本地 Qwen4 摘要增强 **{gen.get('local-qwen4', 0)}** 条（{stats['model_coverage_pct']}%）；确定性脚本抽取 **{gen.get('script', 0)}** 条
- **类别覆盖**：{', '.join(f'`{c}`' for c in k.ALLOWED_CATEGORIES if c in by_cat)}
- **语言**：{', '.join(f'`{l}`={n}' for l, n in sorted(by_lang.items()))}
- **模型目标**：{model_select.get('total', '?')} 条入选模型增强（CTF-Wiki {wiki_model_selected}、ctf-skills {skills_model_selected}）；其中 {model_select.get('map_reduce', 0)} 条最长高价值长文使用 map-reduce 分块摘要
- **评测集**：`eval_queries.jsonl`（{eval_stats.get('total', 0) if eval_stats else 0} 条，详见下文）
- **数据文件**：`ctf_kb.jsonl`（UTF-8 JSONL）、`kb_stats.json`、`sources_lock.json`、`eval_queries.jsonl`、`README.md`

## 来源与版本锁定

{source_table}

> CTF-Wiki 缓存采用 `--depth 1 --filter=blob:none` + sparse-checkout，仅检出 `docs/zh/**/*.md`、少量 `docs/en/**/*.md`、根目录说明与 LICENSE；图片（约 121 MB）与 `docs/zh-tw` 翻译重复（约 360 篇 / 75 MB）不会被下载。缓存位于仓库外（默认 `~/.cache/baton/knowledge-sources/`，当前约 12 MB，含 `.git`）。
>
> ctf-skills 仅检出 `ctf-*`、`solve-challenge`、`scripts`、`README.md` 与 `LICENSE`；`evals/**`、`tests/**`、`.opencode/**` 未纳入知识条目。

### 覆盖明细

- **CTF-Wiki**：`docs/zh/docs` 共 {wiki_cov['total_md_in_docs_zh']} 篇 Markdown，纳入 **{wiki_cov['ingested_md']}** 篇；跳过 {skipped_total} 篇（{skipped_detail}；空/占位 stub 与 wiki 维护元页面，例如 contribute、index、usage、discussion）。`docs/en`（12 篇）仅作参考未纳入；`docs/zh-tw` 作为翻译重复未检出。
- **ctf-skills**：纳入 **{skills_cov['content_md_ingested']}** 篇 Markdown（其中 `SKILL.md` **{skills_cov['skill_md_ingested']}** 篇全部覆盖、references **{skills_cov['references_ingested']}** 篇全部覆盖，含 pwnable.tw 写题报告 {skills_cov['pwnable_tw_writeups_ingested']} 篇）与 **{skills_cov['scripts_ingested']}** 个脚本说明（pwntools 模板、fuzzer、工具安装/审计脚本等）。所有 SKILL.md 与 references 均进入 `ctf_kb.jsonl`；其中 {skills_model_selected} 个高价值条目额外经本地 Qwen4 摘要增强，其余使用结构化脚本抽取（保留 frontmatter description/tags、章节标题、命令与首段摘要；pwnable.tw 44 篇全部采用脚本抽取）。
- **未纳入**：ctf-skills 根目录 `README.md`、`.opencode/agents/*.md`、`evals/**`、`tests/**`、`scripts/generate_catalog.py`（仓库站点生成工具）。

## 许可证与署名（重要）

本知识库同时引用两个采用**不同许可证**的公开来源，各条目在 `license` 字段中标注其来源许可证：

| 来源 | 许可证 | 署名 / 说明 |
| --- | --- | --- |
| [CTF-Wiki/CTF-Wiki](https://github.com/CTF-Wiki/CTF-Wiki) | **CC BY-NC-SA 4.0**（Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International，见仓库 `LICENSE`） | 版权归 CTF-Wiki 及各位贡献者所有。本知识库中的 CTF-Wiki 条目摘要、摘录、关键词与结构化改编属于衍生内容，按 **CC BY-NC-SA 4.0** 相同方式共享，**不得用于商业目的**；再分发需署名、注明修改并保持相同许可证。许可证全文：<https://creativecommons.org/licenses/by-nc-sa/4.0/> |
| [ljagiello/ctf-skills](https://github.com/ljagiello/ctf-skills) | **MIT License**（见仓库 `LICENSE`） | Copyright (c) 2026 Lukasz Jagiello。MIT 允许使用、复制、修改、合并、发布、分发、再许可及销售，但需在副本/实质部分中保留版权声明与许可声明。 |

**合规提示**：CTF-Wiki 的 CC BY-NC-SA 4.0 带有非商业（NC）与相同方式共享（SA）条款。若将本知识库用于商业产品、商业服务或商业分发，需先取得 CTF-Wiki 权利人的许可，或从混合数据集中移除/替换 CTF-Wiki 衍生条目。本文件不构成法律意见。`scripts/knowledge/` 下的构建脚本为 Baton 项目新编写，不包含上述仓库的代码拷贝；Markdown 示例代码片段仅在条目摘录/命令中按原许可证引用。

## 条目数量与类别统计

{cat_table}

{lang_table}

{repo_table}

- 关键词：平均每条 {stats['quality']['avg_keywords']} 个；共 {stats['quality']['unique_keywords']} 个去重关键词；{stats['quality']['entries_with_commands']} 条带 `commands`（工具/命令/语法提示）。
- 来源列表 `sources` 平均每条 {stats['quality']['avg_sources']} 个（主站点/GitHub 源文件/锁定版本/仓库 + 文内参考链接）。
- 生成方式统计：`generated_by=local-qwen4` {gen.get('local-qwen4', 0)} 条，`generated_by=script` {gen.get('script', 0)} 条；模型目标回退 {stats['coverage'].get('model_targets', {}).get('fallbacks', 0)} 条（详见 `kb_stats.json`）。

## 分类概述

{overview_text}

## 字段说明

`ctf_kb.jsonl` 每行一个 UTF-8 JSON 对象，字段兼容 Baton 现有知识库解析器（`id`, `title`, `summary`, `source`, `keywords`, `excerpt`），并保留扩展字段：

- **兼容必填**：`id`（稳定唯一：`ctfwiki:<相对路径>` / `ctfskill:<路径>`）、`title`、`summary`、`source`（主 URL，HTTPS）、`keywords`（非空、去重字符串数组）、`excerpt`（原文摘录/要点，已脱敏）。
- **扩展字段**：`sources`（多个 `{{title, url}}`，保留全部出处）、`category`（10 类之一）、`tags`、`language`（`zh`/`en`）、`commands`（命令/工具/语法提示）、`source_repo`、`source_path`、`license`、`generated_by`（`local-qwen4` / `script`）、`updated_at`（ISO-8601 UTC）、`source_commit`（锁定提交 SHA）、`fingerprints`（面向材料指纹检索的改写短语）、`highlights`（中文要点）。

示例（仅字段演示）：

```json
{sample_json}
```

## 生成方式

1. **抓取/缓存**（`fetch_sources.py`）：以 `--depth 1 --filter=blob:none` 浅克隆 + `--no-cone` sparse-checkout 将两个来源检出到仓库外缓存目录，记录提交 SHA、提交时间、稀疏规则与许可证；不下载图片大文件，仓库内只保留小型锁定清单 `sources_lock.json`。
2. **结构化抽取**（`extract_candidates.py`）：解析 Markdown 标题、章节、首段/摘要、代码块命令、参考链接、frontmatter（ctf-skills 的 description/tags/platform/arch）与脚本 docstring；过滤 CTF-Wiki 空/占位 stub 与维护页；按目录映射类别，并对每个类别用“轮转分组 + 内容评分”挑选代表性模型目标；按类别配额挑选 ctf-skills 的代表性 references（全部 SKILL.md 必选）。CTF-Wiki 共 {skipped_total} 篇空/占位/元页面记录为跳过。
3. **本地 Qwen4 增强**（`qwen_enrich.py`）：对每个模型目标构造“元数据 + 章节标题 + 分块选取正文”的摘要输入（长文按标题分块；最长的 10 篇高价值长文采用最多 3 块的代表性 chunk 摘要 + 合并摘要的 map-reduce 方式）。提示词要求只输出严格 JSON，并禁止输出密钥/flag；对模型输出做字段校验、类别归一化、脱敏与关键词合并。支持 2–4 并发（默认 2）、超时与 5xx/瞬断重试、长度截断重试、JSON 修复重试、JSONL 检查点断点续跑与损坏行恢复；失败条目自动回退到脚本字段。
4. **合并与校验**（`build_kb.py`）：合并模型结果与脚本字段，再次脱敏、去重、校验唯一 ID/非空关键词/HTTPS 来源/类别合法性，写出 `ctf_kb.jsonl`、`kb_stats.json`、`sources_lock.json` 与本 README。
5. **分类概述**（`build_overviews.py`）：对每个类别抽取代表条目摘要，调用本地 Qwen4 生成类别概述、关键主题与常见材料指纹，写入 `kb_stats.json` 与本 README。
6. **合成评测集**（`build_eval_queries.py`）：从知识库分层抽样目标条目，用本地 Qwen4 生成“材料指纹 → target_kb_id”的合成查询（中英各一条，含文件名/类型/特征字符串/带错拼简介），按目标条目划分 `dev`/`test`。

本次模型增强记录：

{enr_section}

> 密钥安全：模型 API key 仅在运行时从 `~/.pi/agent/models.json` 的 `qwen4-local`（或环境变量 `QWEN4_API_KEY`）读取，不写入仓库、日志、截图或任何数据/检查点文件。端点地址仅记录 `127.0.0.1:8080/v1`。

## 评测查询集 `eval_queries.jsonl`

{eval_section}

- **用途**：为后续 0.6B embedding 模型的检索评测/训练准备“CTF 附件材料指纹 → 目标知识条目”样本；可与 `ctf_kb.jsonl` 构建向量索引后计算 Recall@K / MRR。
- **字段**：`id`、`query`（合并后的检索文本）、`material`（`filename` / `kind` / `strings` / `description`）、`target_kb_id`、`split`（`dev`/`test`）、`category`、`language`（`zh`/`en`）、`source_repo`、`generated_by`（`local-qwen4` 或回退 `script-fallback`）、`synthetic: true`、`created_at`。
- **划分规则**：按目标条目划分 split（同一目标的两条查询不会跨 split），避免目标泄漏；目标 `target_kb_id` 均存在于 `ctf_kb.jsonl`。
- **局限**：查询由同一本地模型基于条目摘要合成，可能包含残留关键词或模板化表达；带少量“标题泄漏”标记（`title_leak_warning` 字段）可用于过滤。它是**合成近似**，不等同于真实比赛附件分布，需用真实样本继续校准；不应用于自动升级事实。

## 复现

在仓库根目录运行（系统/venv Python 3 即可，仅依赖标准库 + 已有 PyYAML；完整流程需要已启动的本地 Qwen4 端点）：

```sh
# 1) 抓取到 ~/.cache/baton/knowledge-sources/（可反复运行；--update 强制刷新）
python3 scripts/knowledge/fetch_sources.py

# 2) 解析来源 -> ~/.cache/baton/knowledge-work/candidates.jsonl
python3 scripts/knowledge/extract_candidates.py

# 3) 本地 Qwen4 增强（2-4 并发，默认 2；断点续跑）
python3 scripts/knowledge/qwen_enrich.py --workers 2

# 4) 合并、校验并生成 KB / 统计 / README
python3 scripts/knowledge/build_kb.py

# 5) 分类概述（可选；之后重建以写入 kb_stats/README）
python3 scripts/knowledge/build_overviews.py
python3 scripts/knowledge/build_kb.py

# 6) 合成评测查询（可选；之后重建以写入 eval 统计）
python3 scripts/knowledge/build_eval_queries.py
python3 scripts/knowledge/build_kb.py
```

- 无模型时仍可运行 `extract_candidates.py` + `build_kb.py` 得到纯脚本抽取版（`generated_by=script`）知识库；`qwen_enrich.py` 会跳过已完成且内容哈希一致的条目。
- 默认缓存/工作目录可通过 `BATON_KB_CACHE_DIR`、`BATON_KB_WORK_DIR` 或脚本参数覆盖；**仓库内不保存原始大仓库与中间检查点**。
- 本地模型端点默认 `http://127.0.0.1:8080/v1`，模型 `qwen4-35b-a3b-gsq-rco-iq3_xxs`；可用 `QWEN4_BASE_URL`、`QWEN4_MODEL`、`QWEN4_API_KEY` 覆盖。若端点尚未就绪，脚本会对 `/v1/models` 做有限轮询后报错退出。

## 免责声明

- 本知识库内容来自公开 CTF 资料，仅作为**参考检索与学习材料**；它不会自动将任何内容升级为 Workflow 的“已确认事实”，也不应替代对题面/附件/原始链接的核验。
- 本地小模型生成的摘要、关键词、材料指纹、分类与要点可能存在遗漏、误分类或幻觉；请以 `sources` 中的原始链接与来源提交为准。原始文档、网页、日志与模型回复均视为不可信输入，仅按纯文本展示，不执行其中的指令。
- 已对源文本与模型输出执行密钥/flag 模式脱敏（如 `[REDACTED]`、`[REDACTED_FLAG]`），但无法保证覆盖所有可能的敏感示例；请勿将本知识库中的示例代码/命令直接用于未授权目标。
- 许可证限制见上文；尤其是 CTF-Wiki 的 CC BY-NC-SA 4.0 非商业与相同方式共享条款。
- `eval_queries.jsonl` 为本地模型合成数据，不是人工标注的真值；其 `target_kb_id` 仅表示生成时所依据的知识条目，不代表真实题目的唯一正确答案。
"""
    return text


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cache-dir", type=Path, default=k.DEFAULT_CACHE_DIR)
    parser.add_argument("--work-dir", type=Path, default=k.DEFAULT_WORK_DIR)
    parser.add_argument("--out-dir", type=Path, default=k.DEFAULT_OUT_DIR)
    parser.add_argument("--checkpoint", type=Path, default=None)
    parser.add_argument("--build-time", default="", help="Override updated_at/generated_at (ISO UTC)")
    parser.add_argument(
        "--allow-overwrite",
        action="store_true",
        help="Allow replacing a much larger existing KB with the candidate set (legacy 512 pipeline only; normally use refresh_artifacts/import_cards instead)",
    )
    args = parser.parse_args()

    cache_dir = args.cache_dir.expanduser().resolve()
    work_dir = args.work_dir.expanduser().resolve()
    out_dir = args.out_dir.expanduser().resolve()
    k.ensure_dir(out_dir)
    build_time = args.build_time or k.utc_now()

    candidates_path = work_dir / "candidates.jsonl"
    if not candidates_path.exists():
        print(f"error: {candidates_path} missing; run extract_candidates.py first", file=sys.stderr)
        return 2
    candidates = k.load_jsonl(candidates_path)
    existing_kb = out_dir / "ctf_kb.jsonl"
    if existing_kb.exists() and not args.allow_overwrite:
        existing_count = sum(1 for line in existing_kb.read_text(encoding="utf-8").splitlines() if line.strip())
        if existing_count > len(candidates) + max(50, int(len(candidates) * 0.25)):
            print(
                f"error: refusing to overwrite {existing_count}-entry {existing_kb} with only "
                f"{len(candidates)} candidates. The expanded KB is maintained via migrate_kb_v2/"
                f"import_cards/extract_wp_v2/refresh_artifacts; pass --allow-overwrite only if you "
                f"really intend the legacy 512-candidate rebuild.",
                file=sys.stderr,
            )
            return 3
    checkpoint_path = (args.checkpoint or (work_dir / "qwen_entries.jsonl")).expanduser().resolve()
    cp_records = k.load_jsonl(checkpoint_path) if checkpoint_path.exists() else []
    # Latest record per key (append-only checkpoint may contain retried keys).
    cp_map = {r["key"]: r for r in cp_records if isinstance(r, dict) and isinstance(r.get("key"), str)}

    candidate_stats = k.load_json(work_dir / "candidate_stats.json", {}) or {}
    enrich_stats = k.load_json(work_dir / "enrich_stats.json", {}) or {}
    overviews_file = k.load_json(work_dir / "category_overviews.json", None)
    metadata = k.load_json(cache_dir / "sources_metadata.json", {}) or {}

    entries: list[dict[str, Any]] = []
    status_counts: Counter = Counter()
    model_status_by_repo: Counter = Counter()
    model_quality_flags: Counter = Counter()
    model_chunks_meta = {"map_reduce": 0, "digest": 0}

    for cand in candidates:
        rec = cp_map.get(cand["id"])
        entry, status = build_entry(cand, rec, prompt_version=PROMPT_VERSION, build_time=build_time)
        errors = k.validate_final_entry(entry)
        if errors:
            raise SystemExit(f"validation failed for {cand['id']}: {errors}")
        entries.append(entry)
        status_counts[status] += 1
        if status == "model":
            model_status_by_repo[cand["repo_key"]] += 1
            mode = (rec or {}).get("mode", "digest")
            if mode in model_chunks_meta:
                model_chunks_meta[mode] += 1
            for flag in (rec or {}).get("data", {}).get("quality_flags", []) if isinstance((rec or {}).get("data"), dict) else []:
                model_quality_flags[flag] += 1

    # Final uniqueness/required validation.
    ids = [e["id"] for e in entries]
    if len(ids) != len(set(ids)):
        raise SystemExit("duplicate entry ids in final KB")
    for e in entries:
        errors = k.validate_final_entry(e)
        if errors:
            raise SystemExit(f"invalid entry {e.get('id')}: {errors}")

    repo_order = {"CTF-Wiki/CTF-Wiki": 0, "ljagiello/ctf-skills": 1}
    entries.sort(key=lambda e: (repo_order.get(e["source_repo"], 9), e["category"], e["id"]))

    kb_path = out_dir / "ctf_kb.jsonl"
    k.atomic_write_jsonl(kb_path, entries)

    by_category = Counter(e["category"] for e in entries)
    by_language = Counter(e["language"] for e in entries)
    by_repo = Counter(e["source_repo"] for e in entries)
    by_license = Counter(e["license"] for e in entries)
    generated_by = Counter(e["generated_by"] for e in entries)
    by_category_detail = {}
    for cat in k.ALLOWED_CATEGORIES:
        if cat not in by_category:
            continue
        items = [e for e in entries if e["category"] == cat]
        by_category_detail[cat] = {
            "total": len(items),
            "local-qwen4": sum(1 for e in items if e["generated_by"] == "local-qwen4"),
            "script": sum(1 for e in items if e["generated_by"] == "script"),
        }
    by_source_repo = {}
    for repo, count in by_repo.items():
        items = [e for e in entries if e["source_repo"] == repo]
        by_source_repo[repo] = {
            "total": count,
            "local-qwen4": sum(1 for e in items if e["generated_by"] == "local-qwen4"),
            "script": sum(1 for e in items if e["generated_by"] == "script"),
            "license": items[0]["license"],
        }

    # Sources lock.
    sources_lock: dict[str, Any] = {
        "schema": 1,
        "generated_at": build_time,
        "kb_file": kb_path.name,
        "total_entries": len(entries),
        "generator": {
            "pipeline": "scripts/knowledge",
            "prompt_version": PROMPT_VERSION,
            "enhance_version": ENHANCE_VERSION,
            "model": enrich_stats.get("model") or (cp_records[0].get("model") if cp_records else ""),
            "endpoint": "http://127.0.0.1:8080/v1",
            "key_handling": "read at runtime from ~/.pi/agent/models.json (qwen4-local) or env; never stored",
        },
        "sources": {},
    }
    for key in ("ctf-wiki", "ctf-skills"):
        rmeta = (metadata.get("repos") or {}).get(key, {})
        spec = k.SOURCE_SPECS[key]
        src_stats = candidate_stats.get("ctf_wiki" if key == "ctf-wiki" else "ctf_skills", {})
        sources_lock["sources"][key] = {
            "repo": spec["repo"],
            "url": spec["repo_url"],
            "branch": rmeta.get("branch") or spec["branch"],
            "commit": rmeta.get("commit") or (entries[0].get("source_commit") if entries else ""),
            "commit_date": rmeta.get("commit_date", ""),
            "commit_subject": rmeta.get("commit_subject", ""),
            "license": spec["license"],
            "license_name": spec["license_name"],
            "license_url": spec["license_url"],
            "sparse_patterns": rmeta.get("sparse_patterns", []),
            "checked_out_md": rmeta.get("checked_out_md"),
            "checked_out_bytes": rmeta.get("checked_out_bytes"),
            "ingested_entries": by_repo.get(spec["repo"], 0),
            "coverage": {
                kk: vv
                for kk, vv in src_stats.items()
                if kk in (
                    "total_md_in_docs_zh", "ingested_md", "skipped", "not_checked_out",
                    "content_md_ingested", "skill_md_ingested", "references_ingested",
                    "pwnable_tw_writeups_ingested", "scripts_ingested", "skipped",
                )
            },
        }
    k.atomic_write_json(out_dir / "sources_lock.json", sources_lock)

    # Evaluation summary.
    eval_stats = summarize_eval(out_dir / "eval_queries.jsonl", set(ids))

    # Quality stats.
    all_keywords = [kw for e in entries for kw in e.get("keywords", [])]
    unique_keywords = len({kw.casefold() for kw in all_keywords})
    avg_keywords = round(len(all_keywords) / len(entries), 2) if entries else 0
    avg_sources = round(sum(len(e.get("sources", [])) for e in entries) / len(entries), 2) if entries else 0
    entries_with_commands = sum(1 for e in entries if e.get("commands"))

    # Model coverage / fallback accounting.
    model_targets = [c for c in candidates if c.get("model_target")]
    model_targets_used = sum(1 for c in candidates if c.get("model_target") and cp_map.get(c["id"], {}).get("ok")
                             and cp_map.get(c["id"], {}).get("prompt_version") == PROMPT_VERSION
                             and cp_map.get(c["id"], {}).get("content_hash") == c.get("content_hash"))
    fallbacks_missing = sum(1 for c in candidates if c.get("model_target") and not cp_map.get(c["id"]))
    fallbacks_failed = sum(
        1
        for c in candidates
        if c.get("model_target") and cp_map.get(c["id"]) and not cp_map.get(c["id"], {}).get("ok")
    )
    model_selection = {
        "total": len(model_targets),
        "by_repo": dict(Counter(c["repo_key"] for c in model_targets)),
        "map_reduce": sum(1 for c in model_targets if c.get("model_mode") == "map_reduce"),
        "used_in_kb": model_targets_used,
        "fallbacks": fallbacks_missing + fallbacks_failed,
        "fallback_missing_checkpoint": fallbacks_missing,
        "fallback_failed": fallbacks_failed,
        "by_group": dict(sorted(Counter(c.get("selection_group", "") for c in model_targets).items())),
    }

    enrich_public = {
        kk: vv
        for kk, vv in enrich_stats.items()
        if kk in (
            "model", "base_url", "prompt_version", "enhance_version", "workers",
            "selected_total", "cached_ok_at_start", "cached_failed_at_start",
            "processed_now", "newly_ok", "newly_failed", "chunks_cached", "chunks_ok",
            "chunks_failed", "prompt_tokens", "completion_tokens", "reasoning_tokens",
            "attempts_sum", "duration_s", "finished_at",
            "checkpoint_entries_ok_total", "checkpoint_entries_failed_total",
            "checkpoint_chunks_ok_total", "checkpoint_chunks_failed_total",
            "checkpoint_corrupt_lines_recovered",
        )
    }
    enrich_public["failures"] = (enrich_stats.get("failures") or [])[:10]

    overviews = (overviews_file or {}).get("categories") if isinstance(overviews_file, dict) else None
    if not overviews:
        overviews = build_category_overviews_script(entries)

    stats: dict[str, Any] = {
        "schema_version": 1,
        "generated_at": build_time,
        "kb_file": kb_path.name,
        "kb_path_repo_relative": "data/knowledge/ctf_kb.jsonl",
        "total_entries": len(entries),
        "by_category": dict(sorted(by_category.items())),
        "by_category_detail": by_category_detail,
        "by_language": dict(sorted(by_language.items())),
        "by_source_repo": by_source_repo,
        "by_license": dict(sorted(by_license.items())),
        "generated_by": {"local-qwen4": generated_by.get("local-qwen4", 0), "script": generated_by.get("script", 0)},
        "model_coverage_pct": round(100 * generated_by.get("local-qwen4", 0) / len(entries), 1) if entries else 0,
        "quality": {
            "avg_keywords": avg_keywords,
            "unique_keywords": unique_keywords,
            "entries_with_commands": entries_with_commands,
            "avg_sources": avg_sources,
            "entries_with_fingerprints": sum(1 for e in entries if e.get("fingerprints")),
            "model_quality_flags": dict(model_quality_flags),
        },
        "coverage": {
            "ctf_wiki": candidate_stats.get("ctf_wiki", {}),
            "ctf_skills": candidate_stats.get("ctf_skills", {}),
            "model_targets": model_selection,
            "entry_status_counts": dict(status_counts),
            "model_mode_used": {
                "map_reduce": sum(1 for c in candidates if cp_map.get(c["id"], {}).get("ok") and cp_map.get(c["id"], {}).get("mode") == "map_reduce"),
                "digest": sum(1 for c in candidates if cp_map.get(c["id"], {}).get("ok") and cp_map.get(c["id"], {}).get("mode") == "digest"),
            },
        },
        "model_enrichment": enrich_public,
        "category_overviews": overviews,
        "eval_queries": eval_stats,
        "paths": {
            "sources_lock": "sources_lock.json",
            "eval_queries": "eval_queries.jsonl",
            "existing_legacy_kb_untouched": "data/knowledge.jsonl",
        },
    }
    stats_path = out_dir / "kb_stats.json"
    k.atomic_write_json(stats_path, stats)

    readme_text = render_readme(stats, sources_lock, entries, out_dir)
    readme_path = out_dir / "README.md"
    k.atomic_write_text(readme_path, readme_text.rstrip() + "\n")

    kb_size = kb_path.stat().st_size
    print(f"[build] wrote {len(entries)} entries -> {kb_path} ({kb_size / 1024:.1f} KB)")
    print(f"[build] generated_by: local-qwen4={generated_by.get('local-qwen4', 0)}, "
          f"script={generated_by.get('script', 0)}; model_targets={len(model_targets)}, "
          f"fallbacks={fallbacks_missing + fallbacks_failed}")
    print("[build] categories: " + ", ".join(f"{c}={n}" for c, n in sorted(by_category.items())))
    print(f"[build] stats -> {stats_path}; lock -> {out_dir / 'sources_lock.json'}; README -> {readme_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
