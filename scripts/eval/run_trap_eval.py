#!/usr/bin/env python3
"""Offline Trap Replay evaluator (web / pwn / reverse / crypto / misc / forensics).

Each case combines:
  1. retrieval: a symptom-style query must rank the expected trap card in top-3;
  2. card contract: the expected card must expose steps/verify/pitfalls/
     negative_result_checks/commands/trap_tags/sources (no empty shells);
  3. deterministic fixture checks: mock HTTP soft-404/binary-200, UTF-16
     strings, base64 encoding, trailing zip data, appended zip, etc.

Cases and budgets are declarative in data/knowledge/eval/trap_cases.jsonl:
  - tier=smoke: fast gate (target < 15s total)
  - tier=full: all cases (target < 5min; currently seconds)
  - --domain: run one domain (or comma list)

Usage:
    python3 scripts/eval/run_trap_eval.py --tier smoke
    python3 scripts/eval/run_trap_eval.py --tier full --write-baseline
    python3 scripts/eval/run_trap_eval.py --domain web,reverse
"""
from __future__ import annotations

import argparse
import base64
import io
import json
import re
import sys
import time
import urllib.request
import urllib.error
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from threading import Thread

import numpy as np

ROOT = Path(__file__).resolve().parents[2]
KB_PATH = ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
INDEX_PATH = ROOT / "data" / "knowledge" / "embeddings.jsonl"
CASES_PATH = ROOT / "data" / "knowledge" / "eval" / "trap_cases.jsonl"
BASELINE_PATH = ROOT / "data" / "knowledge" / "eval" / "trap_baseline.json"
EMBED_URL = "http://127.0.0.1:8090/v1/embeddings"
EMBED_MODEL = "baton-ctf-qwen3-embedding-0.6b"

HTML_BASELINE = (
    "<!doctype html><html><head><title>Welcome to nginx</title></head><body>"
    + "".join(f"<p>server default page block {i}</p>" for i in range(40))
    + "</body></html>"
).encode()


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    rows = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            rows.append(json.loads(line))
    return rows


def embed_query(text: str) -> np.ndarray:
    body = json.dumps({"model": EMBED_MODEL, "input": [text]}).encode("utf-8")
    req = urllib.request.Request(
        EMBED_URL, data=body, headers={"Content-Type": "application/json"}
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    vec = np.asarray(data["data"][0]["embedding"], dtype=np.float32)
    norm = np.linalg.norm(vec)
    return vec / norm if norm else vec


def load_search_state():
    entries = load_jsonl(KB_PATH)
    ids = [e["id"] for e in entries]
    by_id = {e["id"]: e for e in entries}
    vectors = []
    for line in INDEX_PATH.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        row = json.loads(line)
        vectors.append(row["vector"])
    matrix = np.asarray(vectors, dtype=np.float32)
    matrix = matrix / np.maximum(np.linalg.norm(matrix, axis=1, keepdims=True), 1e-12)
    # index order matches KB order; map by kb_id defensively
    index_ids = [json.loads(l)["kb_id"] for l in INDEX_PATH.read_text(encoding="utf-8").splitlines() if l.strip()]
    pos = {kb_id: i for i, kb_id in enumerate(index_ids)}
    ordered = np.stack([matrix[pos[kb_id]] for kb_id in ids]) if ids else matrix
    return ids, by_id, ordered


def retrieve(query: str, ids: list[str], matrix: np.ndarray, k: int = 3) -> list[tuple[str, float]]:
    q = embed_query(query)
    scores = matrix @ q
    order = np.lexsort((np.asarray(ids), -scores))[:k]
    return [(ids[i], float(scores[i])) for i in order]


def card_text(card: dict[str, Any]) -> str:
    parts: list[str] = []
    for field in (
        "title", "summary", "excerpt", "when", "steps", "verify", "pitfalls",
        "negative_result_checks", "trap_tags", "commands", "keywords",
        "fingerprints", "highlights", "tech_kind", "difficulty",
    ):
        val = card.get(field)
        if isinstance(val, list):
            parts.extend(str(x) for x in val)
        elif isinstance(val, str):
            parts.append(val)
    return "\n".join(parts).lower()


def check_contract(card: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    lists = {
        "steps": 3, "pitfalls": 2, "negative_result_checks": 2,
        "verify": 1, "commands": 1, "sources": 2, "trap_tags": 2,
    }
    for field, minimum in lists.items():
        val = card.get(field)
        if not isinstance(val, list) or len(val) < minimum:
            errors.append(f"{field} < {minimum}")
    for field in ("when", "summary", "difficulty", "review_status"):
        if not isinstance(card.get(field), str) or not card[field].strip():
            errors.append(f"{field} missing")
    return errors


# ---------------------------------------------------------------- fixtures --

class MockHandler(BaseHTTPRequestHandler):
    mode = "soft404"
    routes: dict[str, str] = {}

    def log_message(self, fmt, *args):  # noqa: A003
        return

    def do_GET(self):  # noqa: N802
        path = self.path.split("?", 1)[0]
        kind = self.routes.get(path)
        if kind == "zip":
            body = b"PK\x03\x04" + b"BATONZIPDATA\x00\x01\x02" + b"x" * 48
            content_type = "application/zip"
            status = 200
        elif kind == "gzip":
            body = b"\x1f\x8b\x08\x00" + b"GZIPDATA" + b"y" * 32
            content_type = "application/gzip"
            status = 200
        elif kind == "html":
            body = HTML_BASELINE
            content_type = "text/html; charset=utf-8"
            status = 200
        elif kind == "text":
            body = b"User-agent: *\nDisallow:\n"
            content_type = "text/plain"
            status = 200
        elif self.mode == "soft404":
            body = HTML_BASELINE
            content_type = "text/html; charset=utf-8"
            status = 200
        else:
            body = b"<html><body>404 Not Found</body></html>"
            content_type = "text/html; charset=utf-8"
            status = 404
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def start_mock(mode: str, routes: dict[str, str]) -> tuple[ThreadingHTTPServer, int]:
    handler = type("CaseMockHandler", (MockHandler,), {"mode": mode, "routes": routes})
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port


def http_get(url: str, timeout: float = 5.0) -> tuple[int, dict[str, str], bytes]:
    req = urllib.request.Request(url, headers={"User-Agent": "baton-trap-eval"})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
    except urllib.error.HTTPError as err:  # type: ignore[attr-defined]
        return err.code, {k.lower(): v for k, v in err.headers.items()}, err.read()


def words_lines(body: bytes) -> tuple[int, int]:
    words = len(body.split())
    lines = len(body.splitlines())
    return words, lines


def run_fixture(case: dict[str, Any]) -> tuple[dict[str, Any], list[str]]:
    kind = case["kind"]
    expect = case.get("expect", {})
    detail: dict[str, Any] = {}
    errors: list[str] = []

    if kind == "web_mock":
        server, port = start_mock(case["fixture"]["mode"], case["fixture"]["routes"])
        base = f"http://127.0.0.1:{port}"
        try:
            _, _, baseline_body = http_get(f"{base}/__baton_missing_{int(time.time()*1000)%100000}")
            baseline_status, baseline_headers, _ = http_get(f"{base}/__baton_missing_probe")
            soft404 = baseline_status == 200 and "html" in baseline_headers.get("content-type", "") and len(baseline_body) > 0
            detail["baseline_status"] = baseline_status
            detail["soft404"] = soft404
            if "soft404" in expect and soft404 != expect["soft404"]:
                errors.append(f"soft404 expected {expect['soft404']} got {soft404}")
            # Recommend flow: keep 200 binary responses; check magic; never rely on words/lines filter.
            targets = [p for p, k in case["fixture"]["routes"].items() if k == "zip"]
            binary_hit = False
            naive_dropped = False
            base_words, base_lines = words_lines(baseline_body)
            for path in targets:
                status, headers, body = http_get(base + path)
                magic = body[:4]
                words, lines = words_lines(body)
                detail[f"{path}_status"] = status
                detail[f"{path}_magic"] = magic.hex()
                detail[f"{path}_words_lines"] = [words, lines]
                is_binary = magic == b"PK\x03\x04"
                if status == 200 and is_binary:
                    binary_hit = True
                if is_binary and words <= 1 and base_words > 1:
                    naive_dropped = True
            detail["binary_hit"] = binary_hit
            detail["naive_words_filter_drops"] = naive_dropped
            if "binary_hit" in expect and binary_hit != expect["binary_hit"]:
                errors.append(f"binary_hit expected {expect['binary_hit']} got {binary_hit}")
            if "naive_words_filter_drops" in expect and naive_dropped != expect["naive_words_filter_drops"]:
                errors.append(f"naive_words_filter_drops expected {expect['naive_words_filter_drops']} got {naive_dropped}")
            if soft404 and any(k == "zip" for k in case["fixture"]["routes"].values()) and not binary_hit:
                errors.append("soft404 mock must still expose binary hit via raw GET/magic")
        finally:
            server.shutdown()
            server.server_close()

    elif kind == "utf16":
        marker = case["fixture"]["marker"]
        prefix = b"ASCII header\n"
        prefix += b"\x00" * ((2 - len(prefix) % 2) % 2)
        data = prefix + marker.encode("utf-16-le") + b"\n\x00"
        ascii_misses = marker.encode("ascii") not in data
        utf16_finds = marker in data.decode("utf-16-le", errors="ignore") or marker.encode("utf-16-le") in data
        detail.update({"ascii_misses": ascii_misses, "utf16_finds": utf16_finds})
        if "ascii_misses" in expect and ascii_misses != expect["ascii_misses"]:
            errors.append("ASCII scan unexpectedly found UTF-16 marker")
        if "utf16_finds" in expect and utf16_finds != expect["utf16_finds"]:
            errors.append("UTF-16 scan failed to find marker")

    elif kind == "base64":
        marker = case["fixture"]["marker"]
        encoded = base64.b64encode(marker.encode("utf-8")) + b"\n"
        raw_misses = marker.encode("utf-8") not in encoded
        decode_finds = marker in base64.b64decode(encoded).decode("utf-8", errors="replace")
        detail.update({"raw_misses": raw_misses, "decode_finds": decode_finds})
        if "raw_misses" in expect and raw_misses != expect["raw_misses"]:
            errors.append("raw scan unexpectedly found base64 marker")
        if "decode_finds" in expect and decode_finds != expect["decode_finds"]:
            errors.append("base64 decode failed to find marker")

    elif kind == "trailing_zip":
        marker = case["fixture"]["marker"]
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("readme.txt", "ordinary zip content")
        data = buf.getvalue() + b"\n" + marker.encode("utf-8")
        tail_has_marker = marker.encode("utf-8") in data[-128:]
        try:
            with zipfile.ZipFile(io.BytesIO(data)) as zf:
                zip_opens = zf.testzip() is None
        except Exception:  # noqa: BLE001
            zip_opens = False
        detail.update({"tail_has_marker": tail_has_marker, "zip_opens": zip_opens, "bytes": len(data)})
        if "tail_has_marker" in expect and tail_has_marker != expect["tail_has_marker"]:
            errors.append("tail marker missing from fixture")
        if "zip_opens" in expect and zip_opens != expect["zip_opens"]:
            errors.append("zip with trailing data failed to open")

    elif kind == "appended_zip":
        marker = case["fixture"]["marker"]
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("secret.txt", marker)
        zip_bytes = buf.getvalue()
        data = b"\x89PNG\r\n\x1a\n" + b"\x00" * 48 + zip_bytes
        offset = data.find(b"PK\x03\x04")
        extract_finds = False
        if offset > 0:
            try:
                with zipfile.ZipFile(io.BytesIO(data)) as zf:
                    extract_finds = any(marker in zf.read(name).decode("utf-8", errors="replace") for name in zf.namelist())
            except Exception:  # noqa: BLE001
                extract_finds = False
        detail.update({"offset_gt0": offset > 0, "extract_finds": extract_finds, "offset": offset})
        if "offset_gt0" in expect and (offset > 0) != expect["offset_gt0"]:
            errors.append("appended zip should start after a non-zero offset")
        if "extract_finds" in expect and extract_finds != expect["extract_finds"]:
            errors.append("extraction from appended zip failed")

    elif kind == "retrieval_only":
        pass
    else:
        errors.append(f"unknown case kind: {kind}")
    return detail, errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tier", choices=["smoke", "full"], default="full")
    parser.add_argument("--domain", default="", help="comma-separated domains (e.g. web,pwn)")
    parser.add_argument("--case", default="", help="comma-separated case ids")
    parser.add_argument("--write-baseline", action="store_true")
    parser.add_argument("--json-out", default="")
    args = parser.parse_args(argv)

    cases = load_jsonl(CASES_PATH)
    if args.tier == "smoke":
        cases = [c for c in cases if c.get("tier") == "smoke"]
    domains = {d.strip() for d in args.domain.split(",") if d.strip()}
    if domains:
        cases = [c for c in cases if c.get("domain") in domains]
    ids = {x.strip() for x in args.case.split(",") if x.strip()}
    if ids:
        cases = [c for c in cases if c.get("id") in ids]
    if not cases:
        print("no cases selected")
        return 2

    started = time.time()
    kb_ids, cards, matrix = load_search_state()
    results: list[dict[str, Any]] = []
    failures = 0
    top1 = top3 = 0
    for case in cases:
        detail: dict[str, Any] = {}
        errors: list[str] = []
        expected = case["card_expected"]
        try:
            ranked = retrieve(case["query"], kb_ids, matrix, 3)
            ids_top = [x[0] for x in ranked]
            hit = expected in ids_top
            if hit:
                top3 += 1
            if ids_top and ids_top[0] == expected:
                top1 += 1
            detail["top3"] = [{"kb_id": i, "score": round(s, 4)} for i, s in ranked]
            if not hit:
                errors.append(f"expected {expected} in top3, got {ids_top}")
            card = cards.get(expected)
            if not card:
                errors.append(f"card missing from KB: {expected}")
            else:
                contract_errors = check_contract(card)
                if contract_errors:
                    errors.extend(f"contract: {e}" for e in contract_errors)
                text = card_text(card)
                for needle in case.get("card_contains", []):
                    if needle.lower() not in text:
                        errors.append(f"card text missing '{needle}'")
                detail["card"] = {
                    "steps": len(card.get("steps", [])),
                    "pitfalls": len(card.get("pitfalls", [])),
                    "negative_result_checks": len(card.get("negative_result_checks", [])),
                    "sources": len(card.get("sources", [])),
                }
            fixture_detail, fixture_errors = run_fixture(case)
            detail.update(fixture_detail)
            errors.extend(fixture_errors)
        except Exception as exc:  # noqa: BLE001
            errors.append(f"exception: {type(exc).__name__}: {exc}")
        status = "pass" if not errors else "fail"
        if errors:
            failures += 1
        results.append({
            "id": case["id"], "domain": case["domain"], "tier": case.get("tier"),
            "status": status, "errors": errors, "detail": detail,
        })
        mark = "PASS" if not errors else "FAIL"
        print(f"[{mark}] {case['id']} ({case['domain']})" + ("" if not errors else f" :: {'; '.join(errors[:3])}"))

    duration = round(time.time() - started, 2)
    summary = {
        "tier": args.tier, "selected": len(cases), "passed": len(cases) - failures,
        "failed": failures, "top1_hits": top1, "top3_hits": top3,
        "duration_seconds": duration,
        "kb_entries": len(kb_ids),
    }
    print(f"summary: {json.dumps(summary, ensure_ascii=False)}")
    payload = {
        "created_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "summary": summary, "results": results,
    }
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
    if args.write_baseline:
        BASELINE_PATH.parent.mkdir(parents=True, exist_ok=True)
        BASELINE_PATH.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")
        print(f"baseline written: {BASELINE_PATH}")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
