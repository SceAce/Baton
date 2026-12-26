#!/usr/bin/env python3
"""Generate curated v2 technique/playbook cards from specs + KB evidence.

Specs live in docs/reports/cards/p0_specs_20261226.json.  The model receives
the curated outline, the supplied authoritative sources, and excerpts of KNOWN
KB/new-WP entries matched by keywords; it must stay grounded in that evidence.
Sources/evidence_wp are filled by this script (never invented by the model).

Usage:
    python3 scripts/knowledge/generate_cards_v2.py --limit 2 --dry-run
    python3 scripts/knowledge/generate_cards_v2.py --write
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "knowledge"))
from enrich_card_v2 import DEFAULT_ENDPOINT, DEFAULT_MODEL, parse_json, resolve_key  # noqa: E402
from extract_wp_v2 import redact  # noqa: E402
from migrate_kb_v2 import ALLOWED_DIFFICULTY, load_kb  # noqa: E402

SPECS = ROOT / "docs" / "reports" / "cards" / "p0_specs_20261226.json"
KB = ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
NEW_CARDS = ROOT / "scrape" / "hardwp" / "cards_v2.jsonl"
OUT = ROOT / "docs" / "reports" / "cards" / "p0_cards_20261226.jsonl"
CKPT = ROOT / "scrape" / "cards_p0_checkpoint.jsonl"

SYSTEM_PROMPT = """你是 CTF 知识库的资深出题/解题教练。根据给定的「主题/大纲/来源/证据片段」，写一张可检索、可执行的知识卡片。

要求：
- 只能基于给定大纲与证据，不要编造 CVE、版本号、命令输出、flag 或未给出的工具行为；不确定处写“按目标环境确认”。
- title 用通用技术名，不含赛事/题目/年份；summary 100-220 字说清“什么特征/用什么方法/达到什么效果”。
- keywords 12-20 个通用技术词/症状词；fingerprints 6-10 条“解题者会怎么搜”的症状/材料/报错短语。
- excerpt 摘录最关键的判据/参数/公式（≤200 字）；commands 2-4 条可复用命令/片段（每条 ≤160 字）。
- highlights 3-5 条要点；when 说清适用条件；steps 4-6 步具体操作流程；verify 1-3 条验证；pitfalls 3-5 条具体坑；negative_result_checks 2-3 条“工具说没有/失败时先检查什么”。
- trap_tags 2-6 个短标签；difficulty 取 entry/medium/hard；playbook 类要给出阶段化流程与跨阶段检查点。
- 不要输出真实 flag、密码、token、私钥、内网地址；只输出 JSON 对象，不要 markdown 代码块/解释。

输出 JSON schema：
{
  "title": str, "summary": str, "keywords": [str], "fingerprints": [str],
  "excerpt": str, "commands": [str], "highlights": [str], "when": str,
  "steps": [str], "verify": [str], "pitfalls": [str],
  "negative_result_checks": [str], "trap_tags": [str], "difficulty": str
}"""


def clean_str(value: Any, limit: int) -> str:
    if not isinstance(value, str):
        return ""
    s = re.sub(r"\s+", " ", redact(value)).strip()
    if len(s) > limit:
        s = s[: max(1, limit - 1)].rstrip() + "…"
    return s


def clean_list(value: Any, max_items: int, max_len: int, min_len: int = 2) -> list[str]:
    if not isinstance(value, list):
        return []
    out: list[str] = []
    for item in value:
        s = clean_str(item, max_len)
        if len(s) < min_len or s in out:
            continue
        out.append(s)
        if len(out) >= max_items:
            break
    return out


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    return [json.loads(l) for l in path.read_text(encoding="utf-8").splitlines() if l.strip()]


def evidence_pool() -> list[dict[str, Any]]:
    pool = load_kb(KB)
    # New WP cards are not in KB yet when this runs; include them so their IDs
    # can be cited and they exist after import.
    pool.extend(load_jsonl(NEW_CARDS))
    return pool


def find_evidence(spec: dict[str, Any], pool: list[dict[str, Any]], limit: int = 4) -> list[dict[str, Any]]:
    needles = [k.casefold() for k in spec.get("evidence_keywords", []) if k]
    scored: list[tuple[int, dict[str, Any]]] = []
    for r in pool:
        rid = r.get("id", "")
        text = " ".join([
            rid, r.get("title", ""), r.get("summary", ""),
            " ".join(r.get("keywords", []) or []),
            " ".join(r.get("fingerprints", []) or []),
        ]).casefold()
        score = sum(3 if n in rid.casefold() or n in r.get("title", "").casefold() else 1 for n in needles if n in text)
        if score <= 0:
            continue
        # prefer wp/tech/cards and hard; avoid generic ctfwiki when a card exists
        bonus = 2 if rid.startswith(("wp:", "tech:")) else 0
        bonus += 1 if r.get("difficulty") == "hard" else 0
        scored.append((score + bonus, r))
    scored.sort(key=lambda x: (-x[0], str(x[1].get("id"))))
    out: list[dict[str, Any]] = []
    seen_prefix: dict[str, int] = {}
    for _, r in scored:
        prefix = r["id"].split(":", 1)[0]
        if seen_prefix.get(prefix, 0) >= 2:
            continue
        seen_prefix[prefix] = seen_prefix.get(prefix, 0) + 1
        out.append(r)
        if len(out) >= limit:
            break
    return out


def evidence_text(entries: list[dict[str, Any]]) -> str:
    parts = []
    for e in entries:
        parts.append(
            f"- [{e['id']}] {e.get('title','')}\n"
            f"  summary: {e.get('summary','')[:240]}\n"
            f"  steps: {' | '.join((e.get('steps') or [])[:3])[:300]}\n"
            f"  pitfalls: {' | '.join((e.get('pitfalls') or [])[:2])[:240]}"
        )
    return "\n".join(parts)


def call_model(endpoint: str, model: str, key: str, user: str, max_tokens: int = 3600, timeout: int = 300) -> str:
    import urllib.request
    body = {
        "model": model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": user},
        ],
        "temperature": 0.1,
        "max_tokens": max_tokens,
        "stream": False,
    }
    req = urllib.request.Request(
        endpoint.rstrip("/") + "/chat/completions",
        data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return data["choices"][0]["message"]["content"]


def normalize(raw: dict[str, Any], spec: dict[str, Any], ev: list[dict[str, Any]], now: str) -> tuple[dict[str, Any] | None, list[str]]:
    errors: list[str] = []
    title = clean_str(raw.get("title"), 100) or spec["title"]
    summary = clean_str(raw.get("summary"), 420)
    keywords = clean_list(raw.get("keywords"), 20, 48, 2)
    fingerprints = clean_list(raw.get("fingerprints"), 10, 100, 4)
    excerpt = clean_str(raw.get("excerpt"), 320)
    commands = clean_list(raw.get("commands"), 4, 160, 4)
    highlights = clean_list(raw.get("highlights"), 5, 220, 6)
    when = clean_str(raw.get("when"), 200)
    steps = clean_list(raw.get("steps"), 6, 220, 6)
    verify = clean_list(raw.get("verify"), 3, 200, 4)
    pitfalls = clean_list(raw.get("pitfalls"), 5, 220, 6)
    neg = clean_list(raw.get("negative_result_checks"), 4, 220, 6)
    trap_tags = clean_list(raw.get("trap_tags"), 8, 40, 1)
    difficulty = clean_str(raw.get("difficulty"), 12).lower()
    if difficulty not in ALLOWED_DIFFICULTY:
        difficulty = spec.get("difficulty", "hard")
    if len(summary) < 40:
        errors.append("summary too short")
    if len(keywords) < 8:
        errors.append("keywords < 8")
    if len(fingerprints) < 5:
        errors.append("fingerprints < 5")
    if not excerpt:
        errors.append("excerpt empty")
    if len(steps) < 4:
        errors.append("steps < 4")
    if len(pitfalls) < 3:
        errors.append("pitfalls < 3")
    if len(neg) < 2:
        errors.append("negative_result_checks < 2")
    if len(commands) < 2:
        errors.append("commands < 2")
    if errors:
        return None, errors
    sources: list[dict[str, str]] = []
    seen: set[str] = set()
    for s in spec.get("sources", []):
        url = s.get("url", "")
        if url.startswith("https://") and url not in seen:
            seen.add(url)
            sources.append({"title": s.get("title", url), "url": url})
    evidence_ids: list[str] = []
    for e in ev:
        evidence_ids.append(e["id"])
        src = e.get("source", "")
        if isinstance(src, str) and src.startswith("https://") and src not in seen:
            seen.add(src)
            sources.append({"title": f"证据: {e.get('title', e['id'])}"[:120], "url": src})
    if len(sources) < 2:
        errors.append("sources < 2")
    if errors:
        return None, errors
    card = {
        "id": spec["id"],
        "title": title,
        "summary": summary,
        "source": sources[0]["url"],
        "keywords": keywords,
        "excerpt": excerpt,
        "sources": sources[:6],
        "category": spec["category"],
        "tags": ["tech", spec.get("tech_kind", "technique"), spec["category"], "curated"],
        "language": "zh",
        "commands": commands,
        "fingerprints": fingerprints,
        "highlights": highlights,
        "when": when or summary[:160],
        "steps": steps,
        "verify": verify or commands[:2],
        "pitfalls": pitfalls,
        "negative_result_checks": neg,
        "trap_tags": trap_tags,
        "difficulty": difficulty,
        "tech_kind": spec.get("tech_kind", "technique"),
        "evidence_wp": evidence_ids,
        "schema_version": 2,
        "review_status": "reviewed",
        "license": "see-sources",
        "source_repo": "curated",
        "source_path": "docs/reports/cards/p0_specs_20261226.json",
        "source_commit": "unspecified",
        "generated_by": "local-qwen4",
        "updated_at": now,
    }
    return card, []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--specs", default=str(SPECS))
    parser.add_argument("--out", default=str(OUT))
    parser.add_argument("--ids", default="")
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--max-tokens", type=int, default=3600)
    parser.add_argument("--endpoint", default=DEFAULT_ENDPOINT)
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--api-key", default=None)
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args(argv)

    specs = json.loads(Path(args.specs).read_text(encoding="utf-8"))
    ids = {x.strip() for x in args.ids.split(",") if x.strip()}
    if ids:
        specs = [s for s in specs if s["id"] in ids]
    if args.limit > 0:
        specs = specs[: args.limit]
    pool = evidence_pool()
    key = resolve_key(args.api_key)
    now = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    out_path = Path(args.out)
    done_ids: set[str] = set()
    if out_path.exists():
        done_ids = {json.loads(l)["id"] for l in out_path.read_text(encoding="utf-8").splitlines() if l.strip()}
    ok = fail = 0
    for n, spec in enumerate(specs, 1):
        if spec["id"] in done_ids:
            print(f"[{n}/{len(specs)}] SKIP existing {spec['id']}")
            continue
        ev = find_evidence(spec, pool)
        user = (
            f"主题: {spec['topic']}\n类别: {spec['category']}\n类型: {spec.get('tech_kind')}\n"
            f"工作标题: {spec['title']}\n\n大纲:\n" + "\n".join(f"- {x}" for x in spec.get("outline", [])) +
            "\n\n证据片段（仅可引用这些已知条目）:\n" + (evidence_text(ev) or "(无)") +
            "\n\n请输出 JSON 卡片。"
        )
        card = None
        errors: list[str] = []
        for attempt in range(2):
            try:
                content = call_model(args.endpoint, args.model, key, user, max_tokens=args.max_tokens + attempt * 500)
                raw = parse_json(content)
                card, errors = normalize(raw, spec, ev, now)
                if card:
                    break
            except Exception as exc:  # noqa: BLE001
                errors = [f"{type(exc).__name__}: {str(exc)[:160]}"]
            time.sleep(1.0)
        if not card:
            fail += 1
            print(f"[{n}/{len(specs)}] FAIL {spec['id']}: {errors[:3]}", flush=True)
            continue
        ok += 1
        print(
            f"[{n}/{len(specs)}] OK {card['id']} steps={len(card['steps'])} pitfalls={len(card['pitfalls'])} "
            f"ev={card['evidence_wp']} sources={len(card['sources'])}",
            flush=True,
        )
        if args.write and not args.dry_run:
            out_path.parent.mkdir(parents=True, exist_ok=True)
            with out_path.open("a", encoding="utf-8") as fh:
                fh.write(json.dumps(card, ensure_ascii=False) + "\n")
                fh.flush()
    print(f"done ok={ok} fail={fail} written={'yes' if args.write and not args.dry_run else 'no'}")
    return 0 if fail == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
