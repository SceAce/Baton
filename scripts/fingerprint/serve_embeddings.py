#!/usr/bin/env python3
"""Local OpenAI-compatible embedding service for Baton's fingerprint module.

Endpoints (default bind 127.0.0.1:8090):
  POST /v1/embeddings   {"model": "...", "input": "text" | ["text", ...]}
  GET  /v1/models
  GET  /health

Query instruction convention (important for Baton local_model mode):
  * KB document vectors are built offline by build_index.py (raw text, no prefix).
  * Rust local_model sends the raw probe query text (filename/kind/.../content).
  * By default this server prepends the Qwen3-Embedding instruction
    (``Instruct: ...\\nQuery: ``) to every input that does not already start
    with ``Instruct:``. Use ``--no-auto-instruction`` to disable.
  * Inputs are truncated to --max-length tokens; vectors are L2-normalised and
    rounded to 6 decimal places (same precision as embeddings.jsonl).

The implementation uses only the Python standard library HTTP server + torch,
binds loopback by default, never logs request bodies, and has a small in-memory
LRU cache so repeated KB texts (e.g. the batched `embedding` backend) are cheap.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import signal
import sys
import threading
import time
from collections import OrderedDict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    BASE_MODEL_DIR,
    EMBED_DIM,
    MODEL_ID,
    QUERY_INSTRUCTION,
    format_query_text,
    last_token_pool,
    load_embedding_model,
    resolve_model_paths,
    setup_torch_threads,
    utc_now_iso,
    write_json,
)

MAX_BODY_BYTES = 8 * 1024 * 1024
MAX_INPUTS = 512
ROUND_DECIMALS = 6


class EmbeddingEngine:
    def __init__(
        self,
        model_path: Path,
        adapter_path: Optional[Path],
        *,
        model_name: str,
        device: str,
        dtype: str,
        max_length: int,
        max_chars: int,
        batch_size: int,
        auto_instruction: bool,
        cache_size: int,
    ) -> None:
        import torch

        self.torch = torch
        self.model_name = model_name
        self.max_length = max(1, max_length)
        self.max_chars = max(1, max_chars)
        self.batch_size = max(1, batch_size)
        self.auto_instruction = auto_instruction
        self.cache_size = max(0, cache_size)
        self.cache: "OrderedDict[str, Tuple[float, ...]]" = OrderedDict()
        self.requests = 0
        self.cache_hits = 0
        self.lock = threading.Lock()
        tokenizer, model = load_embedding_model(
            model_path,
            adapter_path=adapter_path,
            device=device,
            dtype=dtype,
            merge_adapter=True,
        )
        self.tokenizer = tokenizer
        self.model = model
        self.device = device
        self.dtype = dtype
        self.dim = int(getattr(model.config, "hidden_size", EMBED_DIM))
        if self.dim != EMBED_DIM:
            print(f"[serve] warning: model dim {self.dim} != expected {EMBED_DIM}", file=sys.stderr)

    def process_text(self, raw: str) -> str:
        text = raw
        if len(text) > self.max_chars:
            text = text[: self.max_chars]
        return format_query_text(text, apply_instruction=self.auto_instruction)

    def _encode_uncached(self, texts: List[str]) -> List[List[float]]:
        torch = self.torch
        results: List[List[float]] = []
        for start in range(0, len(texts), self.batch_size):
            chunk = texts[start : start + self.batch_size]
            encoded = self.tokenizer(
                chunk,
                padding=True,
                truncation=True,
                max_length=self.max_length,
                return_tensors="pt",
            )
            encoded = {key: value.to(self.device) for key, value in encoded.items()}
            with torch.inference_mode():
                output = self.model(**encoded)
                hidden = output.last_hidden_state if hasattr(output, "last_hidden_state") else output[0]
                pooled = last_token_pool(hidden, encoded["attention_mask"])
                pooled = torch.nn.functional.normalize(pooled.float(), p=2, dim=-1)
            for row in pooled.cpu().tolist():
                rounded = []
                for value in row:
                    v = round(float(value), ROUND_DECIMALS)
                    if v == 0.0:
                        v = 0.0
                    rounded.append(v)
                results.append(rounded)
        return results

    def embed(self, raw_inputs: Sequence[str]) -> Tuple[List[List[float]], int]:
        """Return (vectors, total_prompt_tokens) for raw input strings."""
        with self.lock:
            self.requests += 1
            processed = [self.process_text(text) for text in raw_inputs]
            # Token usage for this request (including cached texts / duplicates).
            prompt_tokens = 0
            token_counts: Dict[str, int] = {}
            for text in processed:
                count = token_counts.get(text)
                if count is None:
                    ids = self.tokenizer(
                        text,
                        truncation=True,
                        max_length=self.max_length,
                        add_special_tokens=True,
                    )["input_ids"]
                    count = len(ids)
                    token_counts[text] = count
                prompt_tokens += count

            if self.cache_size <= 0:
                vectors = self._encode_uncached(processed)
                return vectors, prompt_tokens

            keys = [hashlib.sha256(text.encode("utf-8")).hexdigest() for text in processed]
            output: List[Optional[List[float]]] = [None] * len(processed)
            missing_texts: List[str] = []
            missing_positions: List[int] = []
            for i, key in enumerate(keys):
                cached = self.cache.get(key)
                if cached is not None:
                    self.cache.move_to_end(key)
                    self.cache_hits += 1
                    output[i] = list(cached)
                else:
                    missing_positions.append(i)
                    missing_texts.append(processed[i])
            if missing_texts:
                # De-duplicate misses within one request.
                unique_texts: List[str] = []
                unique_index: Dict[str, int] = {}
                positions_by_unique: Dict[int, List[int]] = {}
                for pos, text in zip(missing_positions, missing_texts):
                    if text not in unique_index:
                        unique_index[text] = len(unique_texts)
                        unique_texts.append(text)
                    positions_by_unique.setdefault(unique_index[text], []).append(pos)
                encoded = self._encode_uncached(unique_texts)
                for uid, vector in enumerate(encoded):
                    key = hashlib.sha256(unique_texts[uid].encode("utf-8")).hexdigest()
                    self.cache[key] = tuple(vector)
                    self.cache.move_to_end(key)
                    for pos in positions_by_unique[uid]:
                        output[pos] = vector
                while len(self.cache) > self.cache_size:
                    self.cache.popitem(last=False)
            return [vec if vec is not None else [] for vec in output], prompt_tokens

    def health(self) -> Dict[str, Any]:
        return {
            "status": "ok",
            "model": self.model_name,
            "dim": self.dim,
            "device": self.device,
            "dtype": self.dtype,
            "max_length": self.max_length,
            "auto_instruction": self.auto_instruction,
            "query_instruction": QUERY_INSTRUCTION if self.auto_instruction else None,
            "cache_entries": len(self.cache),
            "requests": self.requests,
            "cache_hits": self.cache_hits,
        }


def make_handler(engine: EmbeddingEngine):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"
        server_version = "BatonLocalEmbeddings/1.0"

        def log_message(self, fmt: str, *args: Any) -> None:  # noqa: A003
            # Never log request lines/bodies; keep stderr clean.
            return

        def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
            body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass
            self.close_connection = True

        def _error(self, status: int, message: str, err_type: str = "invalid_request_error") -> None:
            self._send_json(
                status,
                {"error": {"message": message, "type": err_type, "param": None, "code": None}},
            )

        def do_GET(self) -> None:  # noqa: N802
            path = urlsplit(self.path).path.rstrip("/") or "/"
            if path == "/health":
                self._send_json(200, engine.health())
                return
            if path == "/v1/models":
                self._send_json(
                    200,
                    {
                        "object": "list",
                        "data": [
                            {
                                "id": engine.model_name,
                                "object": "model",
                                "created": 0,
                                "owned_by": "baton-local",
                            }
                        ],
                    },
                )
                return
            self._error(404, "not found", "not_found")

        def do_POST(self) -> None:  # noqa: N802
            path = urlsplit(self.path).path.rstrip("/") or "/"
            if path != "/v1/embeddings":
                self._error(404, "not found", "not_found")
                return
            try:
                self._handle_embeddings()
            except Exception as exc:  # defensive: never echo request content
                print(f"[serve] internal error: {type(exc).__name__}", file=sys.stderr, flush=True)
                try:
                    self._error(500, "internal embedding error", "server_error")
                except Exception:
                    pass

        def _handle_embeddings(self) -> None:
            transfer = (self.headers.get("Transfer-Encoding") or "").lower()
            if "chunked" in transfer:
                self._error(400, "chunked request bodies are not supported; send Content-Length")
                return
            raw_length = self.headers.get("Content-Length")
            if raw_length is None:
                self._error(411, "Content-Length required")
                return
            try:
                length = int(raw_length)
            except ValueError:
                self._error(400, "invalid Content-Length")
                return
            if length < 0 or length > MAX_BODY_BYTES:
                self._error(413, "request body too large")
                return
            body = self.rfile.read(length)
            if len(body) != length:
                self._error(400, "incomplete request body")
                return
            try:
                payload = json.loads(body.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                self._error(400, "request body must be valid UTF-8 JSON")
                return
            if not isinstance(payload, dict):
                self._error(400, "request body must be a JSON object")
                return

            raw_input = payload.get("input")
            if isinstance(raw_input, str):
                inputs = [raw_input]
            elif isinstance(raw_input, list):
                if not raw_input:
                    self._error(400, "input must not be an empty array")
                    return
                if len(raw_input) > MAX_INPUTS:
                    self._error(400, f"too many inputs (max {MAX_INPUTS})")
                    return
                if any(not isinstance(item, str) for item in raw_input):
                    self._error(400, "input must be a string or an array of strings")
                    return
                inputs = list(raw_input)
            else:
                self._error(400, "input must be a string or an array of strings")
                return

            model = payload.get("model")
            if model is None:
                model_out = engine.model_name
            elif isinstance(model, str) and model.strip():
                # Accept any non-empty model id for client convenience; echo it.
                model_out = model.strip()
            else:
                self._error(400, "model must be a non-empty string")
                return

            encoding_format = payload.get("encoding_format")
            if encoding_format not in (None, "float"):
                self._error(400, "only encoding_format=float is supported")
                return

            started = time.time()
            vectors, prompt_tokens = engine.embed(inputs)
            if len(vectors) != len(inputs) or any(len(v) != engine.dim for v in vectors):
                self._error(500, "embedding dimension mismatch", "server_error")
                return
            elapsed_ms = int((time.time() - started) * 1000)
            data = [
                {"object": "embedding", "index": i, "embedding": vector}
                for i, vector in enumerate(vectors)
            ]
            response = {
                "object": "list",
                "data": data,
                "model": model_out,
                "usage": {
                    "prompt_tokens": prompt_tokens,
                    "total_tokens": prompt_tokens,
                    "latency_ms": elapsed_ms,
                },
            }
            self._send_json(200, response)

    return Handler


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--model", default=None, help="merged model dir (default models/fingerprint/qwen3-embedding-0.6b-ctf)")
    parser.add_argument("--base-model", default=str(BASE_MODEL_DIR))
    parser.add_argument("--adapter", default=None, help="LoRA adapter dir (used only if --model is the base model)")
    parser.add_argument("--model-name", default=MODEL_ID, help="canonical id returned by /v1/models")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8090)
    parser.add_argument("--device", choices=["auto", "cpu", "cuda"], default="auto")
    parser.add_argument("--dtype", choices=["float32", "bfloat16"], default="float32")
    parser.add_argument("--threads", type=int, default=0)
    parser.add_argument("--max-length", type=int, default=320)
    parser.add_argument("--max-chars", type=int, default=16000)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--cache-size", type=int, default=2048, help="LRU embedding cache entries (0 disables)")
    parser.add_argument(
        "--auto-instruction",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="prepend Qwen3 query instruction to inputs not starting with 'Instruct:' (default: on)",
    )
    parser.add_argument("--ready-file", default=None, help="write JSON readiness info after binding")
    parser.add_argument("--warmup", action=argparse.BooleanOptionalAction, default=True)
    args = parser.parse_args(argv)

    import torch

    if args.device == "cpu":
        device = "cpu"
    elif args.device == "cuda":
        if not torch.cuda.is_available():
            raise SystemExit("CUDA requested but not available")
        device = "cuda"
    else:
        device = "cuda" if torch.cuda.is_available() else "cpu"
    threads = setup_torch_threads(args.threads or None)

    model_path, adapter_path = resolve_model_paths(args.model, args.adapter, args.base_model)
    if not (model_path / "config.json").exists():
        raise SystemExit(
            f"embedding model not found: {model_path}. Run train_embedding.py + merge_lora.py first."
        )
    print(f"[serve] loading model={model_path}" + (f" adapter={adapter_path}" if adapter_path else ""), flush=True)
    t0 = time.time()
    engine = EmbeddingEngine(
        model_path,
        adapter_path,
        model_name=args.model_name,
        device=device,
        dtype=args.dtype,
        max_length=args.max_length,
        max_chars=args.max_chars,
        batch_size=args.batch_size,
        auto_instruction=args.auto_instruction,
        cache_size=args.cache_size,
    )
    if args.warmup:
        engine.embed(["filename: warmup.bin\nkind: binary"])
        engine.requests = 0
        engine.cache_hits = 0
        engine.cache.clear()
    load_seconds = time.time() - t0

    handler = make_handler(engine)
    try:
        server = ThreadingHTTPServer((args.host, args.port), handler)
    except OSError as exc:
        raise SystemExit(f"cannot bind {args.host}:{args.port}: {exc}") from exc
    server.daemon_threads = True
    actual_port = server.server_address[1]
    url = f"http://{args.host}:{actual_port}"
    print(
        f"[serve] ready {url} model={args.model_name} dim={engine.dim} "
        f"device={device} threads={threads} max_length={engine.max_length} "
        f"auto_instruction={engine.auto_instruction} cache={engine.cache_size} "
        f"load={load_seconds:.1f}s",
        flush=True,
    )
    if args.ready_file:
        write_json(
            Path(args.ready_file).expanduser(),
            {
                "status": "ready",
                "url": url,
                "host": args.host,
                "port": actual_port,
                "model": args.model_name,
                "dim": engine.dim,
                "max_length": engine.max_length,
                "auto_instruction": engine.auto_instruction,
                "started_at": utc_now_iso(),
            },
        )

    stop_event = threading.Event()

    def _stop(signum, frame):  # noqa: ANN001
        stop_event.set()
        threading.Thread(target=server.shutdown, daemon=True).start()

    try:
        signal.signal(signal.SIGTERM, _stop)
        signal.signal(signal.SIGINT, _stop)
    except ValueError:
        pass
    try:
        server.serve_forever(poll_interval=0.25)
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        print("[serve] stopped", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
