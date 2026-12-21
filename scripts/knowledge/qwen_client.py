#!/usr/bin/env python3
"""Minimal local Qwen (OpenAI-compatible) client and JSONL checkpoint helper.

Safety properties:
  * The API key is read from ~/.pi/agent/models.json (provider `qwen4-local`)
    or QWEN4_API_KEY; it is never printed, logged, or written to checkpoints.
  * Only public CTF documentation text is sent to the local endpoint.
  * Structured JSON is required and validated; invalid/truncated responses are
    retried with corrective feedback, and callers fall back to script fields if
    all attempts fail.
"""

from __future__ import annotations

import json
import os
import random
import re
import shutil
import sys
import threading
import time
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

import kb_common as k

DEFAULT_BASE_URL = "http://127.0.0.1:8080/v1"
PI_MODELS_PATH = Path.home() / ".pi" / "agent" / "models.json"


class QwenError(RuntimeError):
    pass


class _HttpStatusError(QwenError):
    def __init__(self, status: int, detail: str):
        super().__init__(f"http {status}")
        self.status = status
        self.detail = detail


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def load_qwen_config() -> dict[str, str]:
    """Resolve endpoint/key/model without ever logging the key."""
    base_url = os.environ.get("QWEN4_BASE_URL", DEFAULT_BASE_URL).rstrip("/")
    api_key = os.environ.get("QWEN4_API_KEY", "")
    model = os.environ.get("QWEN4_MODEL", "")
    source = "environment"
    if not api_key or not model:
        try:
            cfg = json.loads(PI_MODELS_PATH.read_text(encoding="utf-8"))
            prov = (cfg.get("providers") or {}).get("qwen4-local") or {}
            if not api_key:
                api_key = prov.get("apiKey") or ""
            if not model:
                models = prov.get("models") or []
                if models and isinstance(models[0], dict):
                    model = models[0].get("id") or ""
                if not model:
                    model = prov.get("defaultModel") or prov.get("model") or ""
            source = "pi models.json"
        except Exception as exc:  # noqa: BLE001
            raise QwenError(
                f"cannot read {PI_MODELS_PATH} for qwen4-local credentials ({type(exc).__name__}); "
                "set QWEN4_API_KEY / QWEN4_MODEL instead"
            ) from exc
    if not api_key:
        raise QwenError("qwen4-local apiKey not found in environment or ~/.pi/agent/models.json")
    if not model:
        raise QwenError("qwen4-local model id not found")
    return {
        "base_url": base_url,
        "api_key": api_key,
        "model": model,
        "config_source": source,
    }


def _http_request(cfg: dict[str, str], method: str, path: str, body: dict[str, Any] | None, timeout: int) -> dict[str, Any]:
    url = cfg["base_url"].rstrip("/") + path
    data = json.dumps(body).encode("utf-8") if body is not None else None
    req = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={
            "Authorization": "Bearer " + cfg["api_key"],
            "Content-Type": "application/json",
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            parsed = json.loads(raw)
            if not isinstance(parsed, dict):
                raise QwenError("endpoint returned non-object JSON")
            return parsed
    except urllib.error.HTTPError as exc:
        detail = ""
        try:
            detail = exc.read().decode("utf-8", errors="replace")[:300]
        except Exception:  # noqa: BLE001
            pass
        raise _HttpStatusError(exc.code, k.clean_text(detail, max_len=200)) from exc
    except urllib.error.URLError as exc:
        reason = getattr(exc, "reason", exc)
        raise QwenError(f"connection error: {k.clean_text(str(reason), max_len=160)}") from exc


def preflight(cfg: dict[str, str], wait_seconds: int = 30) -> dict[str, Any]:
    """Check GET /v1/models, polling briefly while the local model loads."""
    deadline = time.time() + max(0, wait_seconds)
    last_err = ""
    attempt = 0
    while True:
        attempt += 1
        try:
            data = _http_request(cfg, "GET", "/models", None, timeout=10)
            models = data.get("data") or []
            ids = []
            for item in models:
                if isinstance(item, dict):
                    mid = item.get("id")
                    status = ""
                    if isinstance(item.get("status"), dict):
                        status = item["status"].get("value") or ""
                    ids.append(f"{mid}" + (f" [{status}]" if status else ""))
            print(f"[qwen] preflight ok: {cfg['base_url']} model={cfg['model']} available={ids[:4]}")
            if models and not any(isinstance(m, dict) and m.get("id") == cfg["model"] for m in models):
                print(f"[qwen] warning: configured model {cfg['model']!r} not listed in /models")
            return {"models": ids, "attempts": attempt}
        except Exception as exc:  # noqa: BLE001
            last_err = f"{type(exc).__name__}: {k.clean_text(str(exc), max_len=140)}"
            if time.time() >= deadline:
                raise QwenError(f"local Qwen endpoint unavailable after {attempt} attempt(s): {last_err}") from exc
            time.sleep(min(5, max(1, deadline - time.time())))
            print(f"[qwen] waiting for local model endpoint ({last_err})")


_JSON_FENCE_RE = re.compile(r"^\s*```(?:json|JSON)?\s*\n?(.*?)\n?```\s*$", re.S)


def parse_json_content(content: str) -> Any:
    text = (content or "").strip()
    if not text:
        raise ValueError("empty model content")
    fence = _JSON_FENCE_RE.match(text)
    if fence:
        text = fence.group(1).strip()
    try:
        return json.loads(text)
    except Exception as exc:  # noqa: BLE001
        start_obj = text.find("{")
        start_arr = text.find("[")
        candidates = []
        if start_obj != -1:
            candidates.append((start_obj, text.rfind("}")))
        if start_arr != -1:
            candidates.append((start_arr, text.rfind("]")))
        for start, end in sorted(candidates):
            if end > start:
                try:
                    return json.loads(text[start : end + 1])
                except Exception:  # noqa: BLE001
                    continue
        raise ValueError(f"invalid JSON: {exc}") from exc


def chat_json(
    cfg: dict[str, str],
    messages_or_builder: list[dict[str, str]] | Callable[[int, str], list[dict[str, str]]],
    validator: Callable[[Any], Any],
    *,
    max_tokens: int = 650,
    timeout: int = 180,
    max_retries: int = 4,
    temperature: float = 0.1,
    reasoning_effort: str | None = "none",
    context_label: str = "",
) -> dict[str, Any]:
    """Call chat/completions and return validated JSON data plus usage metadata."""
    t0 = time.time()
    last_err = ""
    feedback = ""
    current_max = max_tokens
    use_response_format = True
    use_reasoning = reasoning_effort is not None
    for attempt in range(1, max_retries + 1):
        messages = (
            messages_or_builder(attempt, feedback)
            if callable(messages_or_builder)
            else messages_or_builder
        )
        body: dict[str, Any] = {
            "model": cfg["model"],
            "messages": messages,
            "temperature": temperature,
            "max_tokens": current_max,
            "stream": False,
        }
        if use_response_format:
            body["response_format"] = {"type": "json_object"}
        if use_reasoning:
            body["reasoning_effort"] = reasoning_effort
        try:
            resp = _http_request(cfg, "POST", "/chat/completions", body, timeout=timeout)
        except _HttpStatusError as exc:
            if exc.status in (400, 422) and (use_response_format or use_reasoning):
                # Compatibility fallback for servers lacking one of the optional parameters.
                if use_response_format:
                    use_response_format = False
                else:
                    use_reasoning = False
                last_err = f"http {exc.status}"
                continue
            if exc.status in (408, 409, 425, 429, 500, 502, 503, 504):
                last_err = f"http {exc.status}"
                sleep_s = min(15, 2 * attempt + random.uniform(0.2, 1.2))
                if attempt < max_retries:
                    time.sleep(sleep_s)
                continue
            raise QwenError(f"http {exc.status}: {exc.detail}") from exc
        except Exception as exc:  # noqa: BLE001 - transport/timeout errors are retryable
            last_err = f"{type(exc).__name__}: {k.clean_text(str(exc), max_len=160)}"
            if attempt < max_retries:
                time.sleep(min(15, 2 * attempt + random.uniform(0.2, 1.2)))
            continue

        choices = resp.get("choices") or []
        if not choices or not isinstance(choices[0], dict):
            last_err = "no choices in response"
            continue
        choice = choices[0]
        message = choice.get("message") or {}
        content = message.get("content") or ""
        finish = choice.get("finish_reason")
        usage = resp.get("usage") or {}
        if finish == "length":
            last_err = "truncated output (finish_reason=length)"
            feedback = "上次输出因长度限制被截断。请输出更精简但字段完整的 JSON，确保花括号/方括号闭合。"
            current_max = min(1400, current_max + 250)
            continue
        try:
            raw = parse_json_content(content)
            data = validator(raw)
        except Exception as exc:  # noqa: BLE001
            last_err = f"invalid model output: {k.clean_text(str(exc), max_len=180)}"
            feedback = (
                f"上次输出无效（{k.clean_text(str(exc), max_len=120)}）。"
                "请只输出一个严格 JSON 对象/数组，不要 Markdown、代码围栏或任何解释，并确保包含全部要求字段。"
            )
            continue
        elapsed = round(time.time() - t0, 2)
        return {
            "data": data,
            "usage": {
                "prompt_tokens": usage.get("prompt_tokens"),
                "completion_tokens": usage.get("completion_tokens"),
                "total_tokens": usage.get("total_tokens"),
                "reasoning_tokens": (usage.get("completion_tokens_details") or {}).get("reasoning_tokens"),
            },
            "attempts": attempt,
            "elapsed_s": elapsed,
            "finish_reason": finish,
            "max_tokens": current_max,
        }
    raise QwenError(
        f"model call failed after {max_retries} attempt(s)"
        + (f" [{context_label}]" if context_label else "")
        + f": {last_err}"
    )


class Checkpoint:
    """Append-only JSONL checkpoint with corruption recovery and resume support."""

    def __init__(self, path: Path | str, label: str = "checkpoint"):
        self.path = Path(path)
        self.label = label
        self.lock = threading.RLock()
        self.records: dict[str, dict[str, Any]] = {}
        self.corrupt_lines = 0
        self.valid_lines = 0
        self._load()

    def _load(self) -> None:
        if not self.path.exists():
            return
        try:
            raw = self.path.read_text(encoding="utf-8", errors="replace")
        except OSError as exc:
            print(f"[checkpoint] {self.label}: cannot read {self.path} ({exc}); starting fresh")
            return
        good: list[dict[str, Any]] = []
        corrupt = 0
        for line in raw.splitlines():
            if not line.strip():
                continue
            try:
                rec = json.loads(line)
            except Exception:  # noqa: BLE001
                corrupt += 1
                continue
            if not isinstance(rec, dict) or not isinstance(rec.get("key"), str) or not rec["key"]:
                corrupt += 1
                continue
            good.append(rec)
        for rec in good:
            self.records[rec["key"]] = rec
        self.valid_lines = len(good)
        self.corrupt_lines = corrupt
        if corrupt:
            ts = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            backup = self.path.with_name(self.path.name + f".corrupt.{ts}")
            try:
                shutil.copy2(self.path, backup)
            except OSError:
                backup = None
            k.atomic_write_jsonl(self.path, [self.records[key] for key in sorted(self.records)])
            print(
                f"[checkpoint] {self.label}: dropped {corrupt} corrupt/truncated line(s); "
                f"kept {len(self.records)} record(s)"
                + (f"; backup={backup.name}" if backup else "")
            )
        print(f"[checkpoint] {self.label}: loaded {len(self.records)} unique record(s) from {self.path}")

    def get(self, key: str, *, input_hash: str | None = None, content_hash: str | None = None) -> dict[str, Any] | None:
        with self.lock:
            rec = self.records.get(key)
            if not rec or not rec.get("ok"):
                return None
            if input_hash is not None and rec.get("input_hash") != input_hash:
                return None
            if content_hash is not None and rec.get("content_hash") != content_hash:
                return None
            return rec

    def append(self, record: dict[str, Any]) -> None:
        if not isinstance(record.get("key"), str) or not record["key"]:
            raise ValueError("checkpoint record requires key")
        record.setdefault("created_at", utc_now())
        with self.lock:
            k.ensure_dir(self.path.parent)
            line = json.dumps(record, ensure_ascii=False, separators=(",", ":"))
            with open(self.path, "a", encoding="utf-8", newline="\n") as fh:
                fh.write(line + "\n")
                fh.flush()
                os.fsync(fh.fileno())
            self.records[record["key"]] = record

    def all_records(self) -> list[dict[str, Any]]:
        with self.lock:
            return list(self.records.values())

    def ok_count(self, kind: str | None = None) -> int:
        with self.lock:
            return sum(
                1
                for rec in self.records.values()
                if rec.get("ok") and (kind is None or rec.get("kind") == kind)
            )

    def failed_count(self, kind: str | None = None) -> int:
        with self.lock:
            return sum(
                1
                for rec in self.records.values()
                if (not rec.get("ok")) and (kind is None or rec.get("kind") == kind)
            )
