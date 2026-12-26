#!/usr/bin/env python3
"""Extract schema-v2 WP cards from fetched writeup pages with local qwen4.

Reads scrape/hardwp/selected.jsonl + scrape/hardwp/pages/*.md and appends
validated cards to scrape/hardwp/cards_v2.jsonl (resume-safe).  Cards carry the
full v2 workflow/trap fields in addition to the classic WP fields.

Secrets/real flags/tickets are redacted from the page before prompting and
from every output field; the output is validated before being written.

Usage:
    python3 scripts/knowledge/extract_wp_v2.py --limit 3 --dry-run
    python3 scripts/knowledge/extract_wp_v2.py            # full selected set
    python3 scripts/knowledge/extract_wp_v2.py --max-chars 9000 --max-tokens 3600
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "knowledge"))
from enrich_card_v2 import DEFAULT_ENDPOINT, DEFAULT_MODEL, parse_json, resolve_key  # noqa: E402
from kb_common import redact_sensitive  # noqa: E402
from migrate_kb_v2 import ALLOWED_DIFFICULTY  # noqa: E402

HARDWP = ROOT / "scrape" / "hardwp"
SELECTED = HARDWP / "selected.jsonl"
PAGES = HARDWP / "pages"
OUT = HARDWP / "cards_v2.jsonl"
FAILS = HARDWP / "extract_v2_failures.jsonl"
CKPT = HARDWP / "extract_v2_checkpoint.jsonl"

CATEGORIES = {"pwn", "web", "reverse", "crypto", "misc", "forensics", "osint", "blockchain", "ai-ml", "android"}
EXTRA_SECRET_RE = re.compile(
    r"(?i)\b(?:dctf|nctf|actf|awdt|ticket|hackergame|hitcon|sekai|kalmar|tsg|jqctf|r3ctf|ductf|redx|ais3|trx|zst|gwctf|dasc|ctf|flag)[A-Za-z0-9_-]*\{[^{}\n]{1,300}\}"
)

SYSTEM_PROMPT = """你是 CTF 知识库的资深出题/解题教练。把一篇 writeup 提炼成一条可检索、可执行的技术知识卡片。忽略导航/广告/评论/队伍信息等噪声。

硬性规则：
1. title 必须是通用技术名（例如「V8 指针压缩下的 OOB 利用」「OAuth 授权码 PKCE 降级」），不能包含赛事名、题目名、年份、队伍名。
2. summary 说清「什么题面/材料特征 / 用什么方法 / 达到什么效果」，100-220 字。
3. keywords 放通用技术术语/攻击名/工具名（12-20 个），题目专名不放。
4. fingerprints 是「解题者会怎么搜」的改写短语（6-10 条），包含症状/材料特征/报错关键词。
5. excerpt 摘录最关键的判据/参数/公式（≤200 字）。
6. commands 给 1-2 条可复用命令或关键 payload/代码调用（每条 ≤160 字）。
7. highlights 3-4 条中文要点；steps 3-5 步具体操作流程（每步可执行/可验证）。
8. verify 1-2 条验证命令/预期结果；pitfalls 2-3 条具体坑（版本限制/默认过滤/退出语义/易误判）；negative_result_checks 2-3 条「工具说没有/失败时先检查什么」。
9. trap_tags 2-5 个短标签；difficulty 取 entry/medium/hard；language 取 zh 或 en。
10. category 只能取：pwn/web/reverse/crypto/misc/forensics/osint/blockchain/ai-ml/android。
11. 不要输出任何真实 flag、ticket、密码、token、私钥、内网地址、网盘链接；必须删掉或写成占位符。
12. 只输出 JSON 对象，不要 markdown 代码块，不要解释。

输出 JSON schema：
{
  "title": str, "summary": str, "keywords": [str], "fingerprints": [str],
  "excerpt": str, "commands": [str], "highlights": [str], "category": str,
  "when": str, "steps": [str], "verify": [str], "pitfalls": [str],
  "negative_result_checks": [str], "trap_tags": [str], "difficulty": str, "language": str
}"""


def redact(text: str) -> str:
    out = redact_sensitive(text or "")
    out = EXTRA_SECRET_RE.sub("[REDACTED_FLAG]", out)
    return out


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
        if len(s) < min_len:
            continue
        if s not in out:
            out.append(s)
        if len(out) >= max_items:
            break
    return out


def slug(text: str, limit: int = 40) -> str:
    s = re.sub(r"[^A-Za-z0-9\u4e00-\u9fff]+", "-", text or "").strip("-")
    s = re.sub(r"-+", "-", s)
    return (s[:limit].strip("-") or "item")


def make_id(row: dict[str, Any]) -> str:
    # Multi-challenge pages can share a wp_url; include the challenge so ids stay unique.
    seed = row["wp_url"] + "|" + str(row.get("challenge", ""))
    h = hashlib.sha1(seed.encode("utf-8")).hexdigest()[:8]
    event = re.sub(r"(?i)\b(?:ctf|quals?|finals?|prelims?)\b", "", row.get("event", ""))
    event = re.sub(r"20\d\d", "", event)
    return f"wp:{row['year']}-{slug(event, 24)}-{slug(row.get('challenge', ''), 28)}-{h}"


def repo_sources(row: dict[str, Any]) -> list[dict[str, str]]:
    sources = [{"title": f"WP: {row.get('event', '')} {row.get('challenge', '')}".strip(), "url": row["wp_url"]}]
    notes = str(row.get("notes", ""))
    m = re.search(r"src_repo=([^\s；;]+)", notes)
    repo = m.group(1) if m else ""
    if not repo:
        m2 = re.search(r"github\.com/([^/]+/[^/]+)", row["wp_url"])
        repo = m2.group(1).replace(".git", "") if m2 else ""
    if repo:
        url = f"https://github.com/{repo}"
        if url.rstrip("/") != row["wp_url"].rstrip("/"):
            sources.append({"title": f"来源仓库/归档: {repo}", "url": url})
    fetch = row.get("fetch_url")
    if len(sources) < 2 and fetch and fetch != row["wp_url"]:
        sources.append({"title": "抓取原文（raw）", "url": fetch})
    if len(sources) < 2:
        sources.append({"title": f"原始题目归档: {row.get('repo', 'archive')}", "url": row.get("fetch_url") or row["wp_url"]})
    return sources[:3]


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            out.append(json.loads(line))
    return out


def append_jsonl(path: Path, obj: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj, ensure_ascii=False) + "\n")
        fh.flush()


def read_page(path: Path, max_chars: int) -> str:
    text = path.read_text(encoding="utf-8", errors="replace")
    text = redact(text)
    # Collapse noise but keep code fences and headings.
    text = re.sub(r"\n{4,}", "\n\n\n", text)
    if len(text) > max_chars:
        head = max_chars - 1800
        text = text[:head] + "\n\n... [中间内容截断] ...\n\n" + text[-1600:]
    return text


def call_model(endpoint: str, model: str, key: str, user: str, max_tokens: int, timeout: int = 300, no_think: bool = False) -> str:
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
    if no_think:
        body["chat_template_kwargs"] = {"enable_thinking": False}
    req = urllib.request.Request(
        endpoint.rstrip("/") + "/chat/completions",
        data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return data["choices"][0]["message"]["content"]


def normalize(raw: dict[str, Any], row: dict[str, Any], now: str) -> tuple[dict[str, Any] | None, list[str]]:
    errors: list[str] = []
    cat = clean_str(raw.get("category"), 20).lower()
    if cat not in CATEGORIES:
        cat = row.get("category") if row.get("category") in CATEGORIES else "misc"
    title = clean_str(raw.get("title"), 100)
    summary = clean_str(raw.get("summary"), 420)
    if not title or len(title) < 4:
        errors.append("title too short/missing")
    if not summary or len(summary) < 30:
        errors.append("summary too short/missing")
    keywords = clean_list(raw.get("keywords"), 20, 48, 2)
    fingerprints = clean_list(raw.get("fingerprints"), 10, 100, 4)
    excerpt = clean_str(raw.get("excerpt"), 320)
    commands = clean_list(raw.get("commands"), 2, 160, 4)
    highlights = clean_list(raw.get("highlights"), 4, 220, 6)
    if len(keywords) < 6:
        errors.append("keywords < 6")
    if len(fingerprints) < 4:
        errors.append("fingerprints < 4")
    if not excerpt:
        errors.append("excerpt missing")
    if len(highlights) < 2:
        errors.append("highlights < 2")
    when = clean_str(raw.get("when"), 160)
    steps = clean_list(raw.get("steps"), 5, 220, 6)
    verify = clean_list(raw.get("verify"), 2, 200, 4)
    pitfalls = clean_list(raw.get("pitfalls"), 3, 220, 6)
    neg = clean_list(raw.get("negative_result_checks"), 3, 220, 6)
    trap_tags = clean_list(raw.get("trap_tags"), 6, 40, 1)
    if len(steps) < 3:
        errors.append("steps < 3")
    if len(pitfalls) < 2:
        errors.append("pitfalls < 2")
    if len(neg) < 2:
        errors.append("negative_result_checks < 2")
    difficulty = clean_str(raw.get("difficulty"), 12).lower()
    if difficulty not in ALLOWED_DIFFICULTY:
        difficulty = row.get("difficulty_hint") if row.get("difficulty_hint") in ALLOWED_DIFFICULTY else "medium"
    language = clean_str(raw.get("language"), 8).lower()
    if language not in {"zh", "en"}:
        zh_count = sum(1 for ch in (summary + "".join(highlights)) if "\u4e00" <= ch <= "\u9fff")
        language = "zh" if zh_count >= 10 else "en"
    if errors:
        return None, errors
    cid = make_id(row)
    sources = repo_sources(row)
    card = {
        "id": cid,
        "title": title,
        "summary": summary,
        "source": row["wp_url"],
        "keywords": keywords,
        "excerpt": excerpt,
        "sources": sources,
        "category": cat,
        "tags": [x for x in [row.get("event", ""), str(row.get("year", "")), row.get("challenge", ""), "writeup", cat] if x][:10],
        "language": language,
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
        "evidence_wp": [cid],
        "schema_version": 2,
        "review_status": "draft",
        "license": "see-sources",
        "source_repo": (re.search(r"src_repo=([^\s；;]+)", str(row.get("notes", ""))) or [None, row.get("repo", "writeup")])[1],
        "source_path": row.get("page_file", ""),
        "source_commit": "unspecified",
        "generated_by": "local-qwen4",
        "updated_at": now,
        "wp_url": row["wp_url"],
        "wp_event": row.get("event", ""),
        "wp_challenge": row.get("challenge", ""),
    }
    return card, []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--selected", default=str(SELECTED))
    parser.add_argument("--pages-dir", default=str(PAGES))
    parser.add_argument("--out", default=str(OUT))
    parser.add_argument("--fails", default=str(FAILS))
    parser.add_argument("--checkpoint", default=str(CKPT))
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--offset", type=int, default=0)
    parser.add_argument("--difficulty", default="", help="only rows with this difficulty_hint (hard/medium)")
    parser.add_argument("--max-chars", type=int, default=9000)
    parser.add_argument("--max-tokens", type=int, default=4200)
    parser.add_argument("--endpoint", default=DEFAULT_ENDPOINT)
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--api-key", default=None)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--fail-fast", action="store_true")
    parser.add_argument("--no-think", action="store_true", help="disable qwen4 thinking (faster; quality must be reviewed)")
    args = parser.parse_args(argv)

    selected = load_jsonl(Path(args.selected).expanduser())
    if args.difficulty:
        selected = [r for r in selected if r.get("difficulty_hint") == args.difficulty]
    selected = selected[args.offset :]
    if args.limit > 0:
        selected = selected[: args.limit]
    done: set[str] = set()
    ckpt_path = Path(args.checkpoint)
    if ckpt_path.exists():
        for line in ckpt_path.read_text(encoding="utf-8").splitlines():
            if line.strip():
                try:
                    rec = json.loads(line)
                    if rec.get("ok"):
                        done.add(rec.get("key") or rec.get("page_file") or rec["wp_url"])
                except Exception:  # noqa: BLE001
                    pass
    out_path = Path(args.out)
    existing_ids: set[str] = set()
    if out_path.exists():
        for line in out_path.read_text(encoding="utf-8").splitlines():
            if line.strip():
                try:
                    existing_ids.add(json.loads(line)["id"])
                except Exception:  # noqa: BLE001
                    pass

    key = resolve_key(args.api_key)
    now = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    todo = [row for row in selected if (row.get("page_file") or row["wp_url"]) not in done]
    print(f"selected={len(selected)} done={len(done)} todo={len(todo)} existing_cards={len(existing_ids)}", flush=True)
    ok = fail = skipped = 0
    t0 = time.time()
    for n, row in enumerate(todo, 1):
        page_path = Path(args.pages_dir) / Path(row["page_file"]).name
        if not page_path.exists():
            fail += 1
            append_jsonl(Path(args.fails), {"wp_url": row["wp_url"], "reason": "page missing", "page_file": row.get("page_file")})
            continue
        page = read_page(page_path, args.max_chars)
        user = (
            f"赛事: {row.get('event')}\n年份: {row.get('year')}\n题目: {row.get('challenge')}\n"
            f"类别提示: {row.get('category')}\n页面: {row['wp_url']}\n\n正文:\n{page}"
        )
        card = None
        errors: list[str] = []
        for attempt in range(2):
            try:
                page_text = page if attempt == 0 else read_page(page_path, max(4500, args.max_chars - 2500))
                user_attempt = (
                    f"赛事: {row.get('event')}\n年份: {row.get('year')}\n题目: {row.get('challenge')}\n"
                    f"类别提示: {row.get('category')}\n页面: {row['wp_url']}\n\n正文:\n{page_text}"
                )
                content = call_model(
                    args.endpoint, args.model, key, user_attempt,
                    max_tokens=args.max_tokens + attempt * 900,
                    no_think=args.no_think,
                )
                raw = parse_json(content)
                card, errors = normalize(raw, row, now)
                if card:
                    break
            except Exception as exc:  # noqa: BLE001
                errors = [f"{type(exc).__name__}: {str(exc)[:160]}"]
            time.sleep(1.0)
        if not card:
            fail += 1
            append_jsonl(Path(args.fails), {
                "wp_url": row["wp_url"], "page_file": row.get("page_file"),
                "errors": errors, "year": row.get("year"), "challenge": row.get("challenge"),
            })
            print(f"[{n}/{len(todo)}] FAIL {row.get('year')} {row.get('challenge')}: {errors[:2]}", flush=True)
            if args.fail_fast:
                break
            continue
        key_id = row.get("page_file") or row["wp_url"]
        if card["id"] in existing_ids and not args.dry_run:
            skipped += 1
            append_jsonl(ckpt_path, {"key": key_id, "wp_url": row["wp_url"], "id": card["id"], "ok": True, "skipped": "id exists"})
            continue
        if not args.dry_run:
            append_jsonl(out_path, card)
            append_jsonl(ckpt_path, {"key": key_id, "wp_url": row["wp_url"], "id": card["id"], "ok": True})
            existing_ids.add(card["id"])
        ok += 1
        elapsed = time.time() - t0
        avg = elapsed / max(1, ok + fail)
        remaining = (len(todo) - n) * avg
        print(
            f"[{n}/{len(todo)}] OK {card['id']} ({card['category']}/{card['difficulty']}) "
            f"steps={len(card['steps'])} pitfalls={len(card['pitfalls'])} avg={avg:.1f}s eta={remaining/60:.0f}m",
            flush=True,
        )
    print(f"done ok={ok} fail={fail} skipped={skipped} elapsed={time.time()-t0:.0f}s", flush=True)
    return 0 if fail == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
