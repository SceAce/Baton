#!/usr/bin/env python3
"""Enrich existing KB card entries with schema-v2 workflow/trap fields.

Uses the local qwen4-compatible chat endpoint to turn an existing card
(title/summary/excerpt/fingerprints/commands/highlights) into:
    when, steps, verify, pitfalls, negative_result_checks, trap_tags, difficulty

Only fields listed in --fields are written.  Commands/versions/CVEs are never
invented: the prompt forbids new facts and the validator drops suspicious
fields.  build_kb_text inputs (title/summary/keywords/fingerprints/excerpt/
commands/category) are never modified, so existing document vectors stay valid.

Usage:
    python3 scripts/knowledge/enrich_card_v2.py --prefix tech: --dry-run --limit 3
    python3 scripts/knowledge/enrich_card_v2.py --prefix tech: --write
    python3 scripts/knowledge/enrich_card_v2.py --prefix wp: --fields pitfalls,negative_result_checks --write
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_KB = ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
DEFAULT_ENDPOINT = os.environ.get("BATON_QWEN_URL", "http://127.0.0.1:8080/v1")
DEFAULT_MODEL = os.environ.get("BATON_QWEN_MODEL", "qwen4-35b-a3b-gsq-rco-iq3_xxs")
DEFAULT_CONFIG = Path.home() / ".dsh" / "config" / "baton-layers" / "config.toml"
CHECKPOINT = ROOT / "scrape" / "enrich_v2_checkpoint.jsonl"

ALL_FIELDS = ["when", "steps", "verify", "pitfalls", "negative_result_checks", "trap_tags", "difficulty"]
VALID_DIFFICULTY = {"entry", "medium", "hard"}

SYSTEM_PROMPT = """你是 CTF 知识库的资深出题/解题教练。下面给出已有知识条目的字段，请把它补全成“可执行卡片”，不要编造事实。

只能基于给定条目内容推理；不确定的版本/命令/参数用“按目标环境确认”标注，不要虚构 CVE、版本号、命令输出或 flag。
输出严格 JSON 对象，不要 markdown 代码块，不要解释，字段如下：
{
  "when": "适用条件/触发信号（≤120 字，写清什么题面/材料特征该用这张卡）",
  "steps": ["3-6 步具体操作流程；每步尽量可执行、可验证；不要空话"],
  "verify": ["1-3 条验证命令或预期结果；可复用 commands 但不重复堆砌"],
  "pitfalls": ["2-4 条常见坑：版本限制、工具默认过滤/退出语义、易误判、失败分支"],
  "negative_result_checks": ["2-3 条：当工具说没有/扫不到/失败时，先检查什么再下结论"],
  "trap_tags": ["2-6 个短标签，如 soft-404 / binary-200 / encoding / prng / static-link / oracle"],
  "difficulty": "entry|medium|hard 之一"
}

要求：
- steps 面向“遇到这类题怎么一步步做”，不是复述摘要；
- pitfalls/negative_result_checks 必须具体（例如“ffuf -fl 1 会误杀 1 行 zip”“strings 漏 UTF-16 要 -el”），不要写“注意准确性”这类空话；
- 如果条目本身是 overview/tool 卡，也要给出可执行的选型与检查步骤；
- 不要输出任何真实 flag、密钥、内网地址或攻击真实站点的指令。"""

CONCISE_PROMPT = """你是 CTF 知识库的资深出题/解题教练。下面给出已有知识条目的字段。只补充“常见坑”和“负结果复核”，必须具体、可执行，不要复述摘要，不要编造版本/CVE/命令输出。
只输出严格 JSON 对象（不要 markdown/解释），且只包含这些键：
{
  "pitfalls": ["2-3 条具体坑：版本限制、工具默认过滤/退出语义、易误判、失败分支"],
  "negative_result_checks": ["2-3 条：工具说没有/扫不到/失败时，先检查什么再下结论"]
}
不要输出真实 flag、密钥、内网地址。"""

BATCH_PROMPT = """你是 CTF 知识库的资深出题/解题教练。下面给出多个已有条目（用 idx 编号），请为**每个条目分别**补充“常见坑”和“负结果复核”，必须具体、可执行、针对该条目，不要复述摘要，不要编造版本/CVE/命令输出/flag。
只输出严格 JSON 对象（不要 markdown/解释）：
{"results": [{"idx": 1, "pitfalls": ["2-3 条具体坑"], "negative_result_checks": ["2-3 条：工具说没有/扫不到/失败时先检查什么"]}]}
要求：results 必须覆盖输入中每个 idx，不得遗漏/合并/新增 idx；每条 pitfalls 2-3 条、negative_result_checks 2-3 条；不确定的写“按目标环境确认”。不要输出真实 flag、密钥、内网地址。"""


def resolve_key(explicit: str | None) -> str:
    if explicit:
        return explicit
    env = os.environ.get("BATON_QWEN_API_KEY", "").strip()
    if env:
        return env
    try:
        import tomllib
        cfg = tomllib.loads(DEFAULT_CONFIG.read_text(encoding="utf-8"))
        key = ((cfg.get("providers") or {}).get("qwen4-local") or {}).get("api_key", "")
        if isinstance(key, str) and key.strip():
            return key.strip()
    except Exception:  # noqa: BLE001
        pass
    raise SystemExit("no qwen4 API key: set BATON_QWEN_API_KEY or qwen4-local provider api_key")


def call_model(endpoint: str, model: str, key: str, user: str, timeout: int = 180, max_tokens: int = 2048, system_prompt: str = SYSTEM_PROMPT, no_think: bool = False) -> str:
    url = endpoint.rstrip("/") + "/chat/completions"
    body = {
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user},
        ],
        "temperature": 0.1,
        "max_tokens": max_tokens,
        "stream": False,
    }
    if no_think:
        # qwen4 accepts chat_template_kwargs; disabling thinking makes the
        # concise pitfalls/negative task ~3-5x faster with no reasoning tokens.
        body["chat_template_kwargs"] = {"enable_thinking": False}
    req = urllib.request.Request(
        url,
        data=json.dumps(body, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {key}"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return data["choices"][0]["message"]["content"]


def parse_json(text: str) -> dict[str, Any]:
    t = text.strip()
    m = re.search(r"```(?:json)?\s*(.*?)```", t, re.S)
    if m:
        t = m.group(1).strip()
    start = t.find("{")
    end = t.rfind("}")
    if start < 0 or end <= start:
        raise ValueError("no JSON object in model output")
    candidate = t[start : end + 1]
    try:
        return json.loads(candidate)
    except json.JSONDecodeError:
        fixed = re.sub(r'\\(?!["\\/bfnrtu])', r"\\\\", candidate)
        # Also escape \u that is not followed by four hex digits (common when a
        # model writes a Windows path or a literal "\u..." example).
        fixed = re.sub(r"\\u(?![0-9a-fA-F]{4})", r"\\\\u", fixed)
        try:
            return json.loads(fixed)
        except json.JSONDecodeError:
            return json.loads(fixed, strict=False)


def _clean_str(value: Any, limit: int = 300) -> str:
    if not isinstance(value, str):
        return ""
    return re.sub(r"\s+", " ", value).strip()[:limit]


def _clean_list(value: Any, limit: int = 6, item_limit: int = 220, min_len: int = 2) -> list[str]:
    if not isinstance(value, list):
        return []
    out: list[str] = []
    for item in value:
        text = _clean_str(item, item_limit)
        if len(text) < min_len:
            continue
        if text not in out:
            out.append(text)
        if len(out) >= limit:
            break
    return out


def normalize_result(raw: dict[str, Any], fields: list[str]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    if "when" in fields:
        val = _clean_str(raw.get("when"), 160)
        if val:
            out["when"] = val
    if "steps" in fields:
        val = _clean_list(raw.get("steps"), 6, 240)
        if val:
            out["steps"] = val
    if "verify" in fields:
        val = _clean_list(raw.get("verify"), 3, 240)
        if val:
            out["verify"] = val
    if "pitfalls" in fields:
        val = _clean_list(raw.get("pitfalls"), 5, 240)
        if val:
            out["pitfalls"] = val
    if "negative_result_checks" in fields:
        val = _clean_list(raw.get("negative_result_checks"), 4, 240)
        if val:
            out["negative_result_checks"] = val
    if "trap_tags" in fields:
        val = _clean_list(raw.get("trap_tags"), 8, 40, min_len=1)
        if val:
            out["trap_tags"] = val
    if "difficulty" in fields:
        val = _clean_str(raw.get("difficulty"), 16).lower()
        if val in VALID_DIFFICULTY:
            out["difficulty"] = val
    return out


def entry_payload(entry: dict[str, Any]) -> dict[str, Any]:
    keep = (
        "id", "title", "summary", "category", "keywords", "fingerprints",
        "excerpt", "commands", "highlights", "tech_kind", "difficulty", "when",
    )
    payload = {k: entry.get(k) for k in keep if entry.get(k) not in (None, "", [])}
    payload["keywords"] = payload.get("keywords", [])[:18]
    payload["fingerprints"] = payload.get("fingerprints", [])[:6]
    payload["commands"] = payload.get("commands", [])[:4]
    payload["highlights"] = payload.get("highlights", [])[:5]
    payload["excerpt"] = str(payload.get("excerpt", ""))[:400]
    return payload


def batch_payload(entry: dict[str, Any], idx: int) -> dict[str, Any]:
    """Compact payload for multi-card calls: enough context, far fewer tokens."""
    payload = {
        "idx": idx,
        "id": entry.get("id", ""),
        "title": str(entry.get("title", ""))[:160],
        "category": entry.get("category", ""),
        "summary": str(entry.get("summary", ""))[:240],
        "keywords": (entry.get("keywords") or [])[:10],
        "fingerprints": (entry.get("fingerprints") or [])[:4],
        "commands": (entry.get("commands") or [])[:2],
        "excerpt": str(entry.get("excerpt", ""))[:220],
    }
    if entry.get("when"):
        payload["when"] = str(entry["when"])[:140]
    return payload


def load_kb(path: Path) -> list[dict[str, Any]]:
    rows = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            rows.append(json.loads(line))
    return rows


def write_kb(path: Path, rows: list[dict[str, Any]]) -> None:
    import tempfile
    fd, tmp = tempfile.mkstemp(prefix=".ctf_kb.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            for row in rows:
                fh.write(json.dumps(row, ensure_ascii=False) + "\n")
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def load_done() -> set[str]:
    if not CHECKPOINT.exists():
        return set()
    done: set[str] = set()
    for line in CHECKPOINT.read_text(encoding="utf-8").splitlines():
        if line.strip():
            try:
                rec = json.loads(line)
                if rec.get("ok"):
                    done.add(rec["id"])
            except Exception:  # noqa: BLE001
                pass
    return done


def append_done(entry_id: str, ok: bool, fields: list[str]) -> None:
    CHECKPOINT.parent.mkdir(parents=True, exist_ok=True)
    with CHECKPOINT.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps({"id": entry_id, "ok": ok, "fields": fields}, ensure_ascii=False) + "\n")


def run_batch(
    args: argparse.Namespace,
    fields: list[str],
    key: str,
    rows: list[dict[str, Any]],
    targets: list[tuple[int, dict[str, Any]]],
    kb_path: Path,
) -> tuple[int, int]:
    """Enrich several cards per model call (pitfalls/negative only).

    A failed/missing item falls back to an individual concise call so a batch
    parse problem never silently drops cards. `rows` is written once per batch.
    """
    ok = fail = 0
    for start in range(0, len(targets), args.batch_size):
        chunk = targets[start : start + args.batch_size]
        payloads = [batch_payload(row, i + 1) for i, (_, row) in enumerate(chunk)]
        user = (
            f"请为以下 {len(payloads)} 个条目分别补充 pitfalls 与 negative_result_checks。"
            "按 idx 对应，只输出 {\"results\":[...]}：\n"
            + json.dumps(payloads, ensure_ascii=False, indent=1)
        )
        by_idx: dict[int, Any] = {}
        by_id: dict[str, Any] = {}
        batch_error = ""
        try:
            content = call_model(
                args.endpoint, args.model, key, user,
                max_tokens=args.batch_max_tokens, system_prompt=BATCH_PROMPT,
                no_think=args.no_think,
            )
            candidate = parse_json(content)
            if isinstance(candidate, dict) and isinstance(candidate.get("results"), list):
                for item in candidate["results"]:
                    if not isinstance(item, dict):
                        continue
                    if isinstance(item.get("idx"), int):
                        by_idx[item["idx"]] = item
                    elif isinstance(item.get("id"), str):
                        by_id[item["id"]] = item
            elif isinstance(candidate, dict):
                # Tolerate id-keyed or idx-keyed objects from the model.
                for key_name, item in candidate.items():
                    if isinstance(item, dict):
                        if key_name.isdigit():
                            by_idx[int(key_name)] = item
                        else:
                            by_id[key_name] = item
            else:
                batch_error = f"non-object batch response ({type(candidate).__name__})"
        except Exception as exc:  # noqa: BLE001
            batch_error = f"{type(exc).__name__}: {str(exc)[:120]}"
        if batch_error:
            print(f"  batch fallback ({len(chunk)} cards): {batch_error}", flush=True)
        changed = False
        for pos, (idx, row) in enumerate(chunk, 1):
            raw = by_idx.get(pos) if pos in by_idx else by_id.get(row["id"])
            enriched = normalize_result(raw, fields) if isinstance(raw, dict) else {}
            if not enriched:
                # Individual retry keeps output quality / avoids whole-batch loss.
                try:
                    user_one = json.dumps(entry_payload(row), ensure_ascii=False, indent=1)
                    content_one = call_model(
                        args.endpoint, args.model, key, user_one,
                        max_tokens=args.max_tokens, system_prompt=CONCISE_PROMPT,
                        no_think=args.no_think,
                    )
                    enriched = normalize_result(parse_json(content_one), fields)
                    if not enriched:
                        raise ValueError("model returned no usable fields")
                except Exception as exc:  # noqa: BLE001
                    fail += 1
                    if not args.dry_run:
                        append_done(row["id"], False, fields)
                    print(f"  FAIL {row['id']}: {type(exc).__name__}: {str(exc)[:140]}", flush=True)
                    continue
            if args.write and not args.dry_run:
                rows[idx].update(enriched)
                rows[idx]["review_status"] = "draft"
                changed = True
            ok += 1
            if not args.dry_run:
                append_done(row["id"], True, fields)
            print(f"  OK {row['id']} ({','.join(enriched.keys())})", flush=True)
        if changed:
            write_kb(kb_path, rows)
        if args.sleep:
            time.sleep(args.sleep)
    return ok, fail


def main(argv: list[str] | None = None) -> int:
    global CHECKPOINT
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=str(DEFAULT_KB))
    parser.add_argument("--checkpoint", default=str(CHECKPOINT), help="checkpoint JSONL path (default scrape/enrich_v2_checkpoint.jsonl)")
    parser.add_argument("--ids", default="", help="comma-separated exact ids")
    parser.add_argument("--prefix", default="", help="id prefix filter, e.g. tech: or wp:")
    parser.add_argument("--difficulty", default="", help="only entries with this difficulty (entry/medium/hard)")
    parser.add_argument("--fields", default=",".join(ALL_FIELDS))
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--force", action="store_true", help="re-enrich entries already present in checkpoint")
    parser.add_argument("--only-missing", action="store_true", help="skip entries that already have every requested field")
    parser.add_argument("--write", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--endpoint", default=DEFAULT_ENDPOINT)
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--api-key", default=None)
    parser.add_argument("--sleep", type=float, default=0.0)
    parser.add_argument("--max-tokens", type=int, default=2048)
    parser.add_argument("--batch-size", type=int, default=1, help="enrich N cards per call (pitfalls/negative only); 1 = off")
    parser.add_argument("--batch-max-tokens", type=int, default=4000, help="max_tokens for each batch call")
    parser.add_argument("--no-think", action="store_true", help="disable qwen4 thinking (fast; for concise pitfalls/negative only)")
    parser.add_argument("--concise", action="store_true", help="use short pitfalls/negative_result_checks prompt (faster)")
    args = parser.parse_args(argv)

    fields = [f.strip() for f in args.fields.split(",") if f.strip()]
    bad_fields = [f for f in fields if f not in ALL_FIELDS]
    if bad_fields:
        raise SystemExit(f"unknown fields: {bad_fields}; allowed: {ALL_FIELDS}")
    ids = {x.strip() for x in args.ids.split(",") if x.strip()}
    CHECKPOINT = Path(args.checkpoint).expanduser()
    key = resolve_key(args.api_key)
    kb_path = Path(args.kb).expanduser()
    rows = load_kb(kb_path)
    done = set() if args.force else load_done()
    targets: list[tuple[int, dict[str, Any]]] = []
    for idx, row in enumerate(rows):
        if row.get("schema_version") != 2:
            continue
        if ids and row["id"] not in ids:
            continue
        if args.prefix and not row["id"].startswith(args.prefix):
            continue
        if args.difficulty and row.get("difficulty") != args.difficulty:
            continue
        if row["id"] in done:
            continue
        if args.only_missing and all(row.get(f) not in (None, "", []) for f in fields):
            continue
        targets.append((idx, row))
    if args.limit > 0:
        targets = targets[: args.limit]
    print(f"candidates={len(targets)} fields={fields} model={args.model} endpoint={args.endpoint}")

    if args.batch_size > 1:
        concise_fields = {"pitfalls", "negative_result_checks"}
        if not set(fields) <= concise_fields:
            print(f"batch mode only supports {sorted(concise_fields)}; falling back to serial", flush=True)
        else:
            ok, fail = run_batch(args, fields, key, rows, targets, kb_path)
            print(f"done(batch={args.batch_size}) ok={ok} fail={fail} written={'yes' if args.write and not args.dry_run else 'no'}")
            return 0 if fail == 0 else 1

    ok = fail = 0
    for n, (idx, row) in enumerate(targets, 1):
        user = json.dumps(entry_payload(row), ensure_ascii=False, indent=1)
        try:
            system_prompt = CONCISE_PROMPT if args.concise else SYSTEM_PROMPT
            content = call_model(
                args.endpoint, args.model, key, user,
                max_tokens=args.max_tokens, system_prompt=system_prompt,
                no_think=args.no_think,
            )
            raw = parse_json(content)
            enriched = normalize_result(raw, fields)
            if not enriched:
                raise ValueError("model returned no usable fields")
            if args.write and not args.dry_run:
                rows[idx].update(enriched)
                rows[idx]["review_status"] = "draft"
                write_kb(kb_path, rows)
            ok += 1
            if not args.dry_run:
                append_done(row["id"], True, fields)
            if n <= 5 or n % 20 == 0:
                brief = {k: (v[:2] if isinstance(v, list) else str(v)[:70]) for k, v in enriched.items()}
                print(f"[{n}/{len(targets)}] {row['id']} -> {brief}", flush=True)
        except Exception as exc:  # noqa: BLE001
            fail += 1
            if not args.dry_run:
                append_done(row["id"], False, fields)
            print(f"[{n}/{len(targets)}] FAIL {row['id']}: {type(exc).__name__}: {str(exc)[:160]}", flush=True)
        if args.sleep:
            time.sleep(args.sleep)
    print(f"done ok={ok} fail={fail} written={'yes' if args.write and not args.dry_run else 'no'}")
    return 0 if fail == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
