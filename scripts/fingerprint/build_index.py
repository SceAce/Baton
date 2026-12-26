#!/usr/bin/env python3
"""Encode the CTF knowledge base with the fine-tuned embedding model.

Writes the precomputed vector index consumed by Baton's Rust `local_model`
fingerprint backend:

  data/knowledge/embeddings.jsonl
    one line per KB entry:
    {"kb_id":"...","model":"baton-ctf-qwen3-embedding-0.6b","dim":1024,"vector":[...]}

  data/knowledge/embeddings.meta.json
    format/version, model id, dimension, KB hash, per-entry doc hashes,
    query instruction convention, threshold hint, timestamps.

KB documents are embedded RAW (no instruction prefix), L2-normalised, rounded
to 6 decimal places. Queries sent to serve_embeddings.py get the Qwen3 query
instruction prefix automatically (auto-instruction is on by default); the Rust
side only sends the raw query text.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    BASE_MODEL_DIR,
    DEFAULT_INDEX_META_PATH,
    DEFAULT_INDEX_PATH,
    EMBED_DIM,
    INDEX_ROUND_DECIMALS,
    INDEX_VERSION,
    KB_TEXT_VERSION,
    MODEL_ID,
    QUERY_INSTRUCTION,
    RESULTS_DIR,
    build_kb_text,
    encode_texts,
    load_embedding_model,
    load_kb_entries,
    resolve_kb_path,
    resolve_model_paths,
    setup_torch_threads,
    sha256_file,
    sha256_text,
    utc_now_iso,
    write_json,
)


def format_vector(values: Sequence[float], decimals: int) -> List[float]:
    out: List[float] = []
    for value in values:
        rounded = round(float(value), decimals)
        if rounded == 0.0:
            rounded = 0.0  # avoid -0.0 in JSON
        out.append(rounded)
    return out


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=None, help="default data/knowledge/ctf_kb.jsonl")
    parser.add_argument("--model", default=None, help="merged model dir (default models/fingerprint/qwen3-embedding-0.6b-ctf)")
    parser.add_argument("--adapter", default=None, help="optional LoRA adapter if no merged model")
    parser.add_argument("--base-model", default=str(BASE_MODEL_DIR))
    parser.add_argument("--model-name", default=MODEL_ID, help="model id recorded in index and expected by Rust config")
    parser.add_argument("--output", default=str(DEFAULT_INDEX_PATH))
    parser.add_argument("--meta", default=str(DEFAULT_INDEX_META_PATH))
    parser.add_argument("--max-length", type=int, default=320)
    parser.add_argument("--max-chars", type=int, default=None, help="override KB doc char cap (default common.KB_TEXT_MAX_CHARS)")
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--device", choices=["auto", "cpu", "cuda"], default="auto")
    parser.add_argument("--dtype", choices=["float32", "bfloat16"], default="float32")
    parser.add_argument("--threads", type=int, default=0)
    parser.add_argument("--decimals", type=int, default=INDEX_ROUND_DECIMALS)
    parser.add_argument("--min-score", type=float, default=None, help="calibrated min_score to record in meta (optional)")
    parser.add_argument("--base-only", action="store_true", help="ignore merged/adapter and use the base model")
    parser.add_argument(
        "--reuse-index",
        action="store_true",
        help="reuse vectors from an existing index whose entry_doc_hashes still match; only encode new/changed KB docs",
    )
    parser.add_argument(
        "--reuse-meta",
        default=None,
        help="previous embeddings.meta.json to compare doc hashes with (default: --meta)",
    )
    args = parser.parse_args(argv)

    import torch

    kb_path = resolve_kb_path(args.kb)
    entries = load_kb_entries(kb_path)
    output_path = Path(args.output).expanduser()
    meta_path = Path(args.meta).expanduser()

    if args.base_only:
        model_path, adapter_path = Path(args.base_model).expanduser(), None
    else:
        model_path, adapter_path = resolve_model_paths(args.model, args.adapter, args.base_model)
    if not (model_path / "config.json").exists():
        raise SystemExit(f"embedding model not found: {model_path} (train + merge_lora.py first)")
    if args.device == "cpu":
        device = "cpu"
    elif args.device == "cuda":
        if not torch.cuda.is_available():
            raise SystemExit("CUDA requested but not available")
        device = "cuda"
    else:
        device = "cuda" if torch.cuda.is_available() else "cpu"
    threads = setup_torch_threads(args.threads or None)

    # Keep the exact KB text builder used during training (same char cap).
    from common import KB_TEXT_MAX_CHARS, build_kb_text as _build_kb_text

    max_chars = args.max_chars or KB_TEXT_MAX_CHARS
    doc_texts = [build_kb_text(entry, max_chars=max_chars) for entry in entries]
    entry_hashes: Dict[str, str] = {
        entry["id"]: sha256_text(doc_texts[i]) for i, entry in enumerate(entries)
    }

    # Optional incremental mode: reuse old vectors for ids whose doc text did
    # not change. Metadata-only KB migrations (new card fields that are not
    # part of build_kb_text) then cost seconds instead of a full re-encode.
    reused: Dict[str, List[float]] = {}
    old_meta: Dict[str, Any] = {}
    if args.reuse_index:
        old_meta_path = Path(args.reuse_meta).expanduser() if args.reuse_meta else meta_path
        if old_meta_path.exists() and output_path.exists():
            old_meta = json.loads(old_meta_path.read_text(encoding="utf-8"))
            old_version = old_meta.get("doc_text_version") or "kbtext-v1"
            reuse_reason = ""
            if old_version != KB_TEXT_VERSION:
                reuse_reason = f"doc_text_version {old_version} != {KB_TEXT_VERSION}"
            elif old_meta.get("max_length") != args.max_length:
                reuse_reason = f"max_length {old_meta.get('max_length')} != {args.max_length}"
            elif old_meta.get("doc_text_max_chars") != max_chars:
                reuse_reason = f"doc_text_max_chars {old_meta.get('doc_text_max_chars')} != {max_chars}"
            elif old_meta.get("index_sha256") and old_meta["index_sha256"] != sha256_file(output_path):
                reuse_reason = "existing index sha256 does not match old meta"
            if reuse_reason:
                print(f"[index] disable reuse: {reuse_reason}; full re-encode required")
                old_meta = {}
        if old_meta:
            old_hashes = old_meta.get("entry_doc_hashes") or {}
            old_vectors: Dict[str, List[float]] = {}
            with output_path.open(encoding="utf-8") as fh:
                for line in fh:
                    line = line.strip()
                    if not line:
                        continue
                    row = json.loads(line)
                    if (
                        isinstance(row, dict)
                        and isinstance(row.get("kb_id"), str)
                        and row.get("model") == args.model_name
                        and isinstance(row.get("vector"), list)
                    ):
                        old_vectors[row["kb_id"]] = row["vector"]
            for entry in entries:
                eid = entry["id"]
                if old_hashes.get(eid) == entry_hashes[eid] and eid in old_vectors:
                    reused[eid] = old_vectors[eid]
            print(f"[index] reuse: {len(reused)}/{len(entries)} vectors unchanged (old meta {old_meta_path})")

    pending = [i for i, entry in enumerate(entries) if entry["id"] not in reused]
    if args.reuse_index and not pending:
        print("[index] all document hashes unchanged; no model encode needed")
        matrix_rows: List[List[float]] = [reused[entry["id"]] for entry in entries]
        dim = len(matrix_rows[0]) if matrix_rows else 0
        encode_seconds = 0.0
        dim = int(dim)
    else:
        t0 = time.time()
        tokenizer, model = load_embedding_model(
            model_path,
            adapter_path=adapter_path,
            device=device,
            dtype=args.dtype,
            merge_adapter=True,
        )
        pending_texts = [doc_texts[i] for i in pending]
        encode_seconds = 0.0
        encoded_pending = None
        if pending_texts:
            t_start = time.time()
            encoded_pending = encode_texts(
                model,
                tokenizer,
                pending_texts,
                device=device,
                max_length=args.max_length,
                batch_size=args.batch_size,
                normalize=True,
                show_progress=True,
                sort_by_length=True,
            )
            encode_seconds = time.time() - t_start
        matrix_rows = []
        pending_map: Dict[int, int] = {idx: pos for pos, idx in enumerate(pending)}
        if encoded_pending is not None:
            pending_matrix = encoded_pending.numpy()
            if pending_matrix.ndim != 2 or pending_matrix.shape[0] != len(pending):
                raise SystemExit(f"unexpected embedding matrix shape: {pending_matrix.shape}")
        for i, entry in enumerate(entries):
            if i in pending_map and encoded_pending is not None:
                matrix_rows.append(pending_matrix[pending_map[i]].tolist())
            else:
                matrix_rows.append(reused[entry["id"]])
        dim = len(matrix_rows[0]) if matrix_rows else 0
    print(
        f"[index] KB={kb_path} entries={len(entries)} model={model_path}"
        + (f" adapter={adapter_path}" if adapter_path else "")
        + f" device={device} threads={threads} max_length={args.max_length} max_chars={max_chars}"
        + (f" reused={len(reused)} encoded={len(pending)}" if args.reuse_index else "")
    )
    if not matrix_rows or dim <= 0:
        raise SystemExit("unexpected empty embedding matrix")
    if dim != EMBED_DIM:
        print(f"[index] warning: embedding dim {dim} != expected {EMBED_DIM}", file=sys.stderr)

    output_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = output_path.with_suffix(output_path.suffix + ".tmp")
    total_bytes = 0
    with open(tmp_path, "w", encoding="utf-8") as fh:
        for i, entry in enumerate(entries):
            vector = format_vector(matrix_rows[i], args.decimals)
            # Sanity: rounding must not zero out the vector.
            norm = sum(v * v for v in vector) ** 0.5
            if norm <= 0.0:
                raise SystemExit(f"zero vector after rounding for {entry['id']}")
            row = {
                "kb_id": entry["id"],
                "model": args.model_name,
                "dim": dim,
                "vector": vector,
            }
            line = json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n"
            fh.write(line)
            total_bytes += len(line.encode("utf-8"))
            entry_hashes[entry["id"]] = sha256_text(doc_texts[i])
    os.replace(tmp_path, output_path)
    index_sha = sha256_file(output_path)

    training_cfg_path = (
        (model_path / "training_config.json")
        if (model_path / "training_config.json").exists()
        else (adapter_path / "training_config.json" if adapter_path else None)
    )
    meta: Dict[str, Any] = {
        "index_version": INDEX_VERSION,
        "created_at": utc_now_iso(),
        "index_path": str(output_path),
        "index_sha256": index_sha,
        "index_size_bytes": total_bytes,
        "model": args.model_name,
        "model_source": str(model_path),
        "adapter_source": str(adapter_path) if adapter_path else None,
        "merged_model": adapter_path is None and model_path != Path(args.base_model).expanduser(),
        "base_model_id": "Qwen/Qwen3-Embedding-0.6B",
        "dim": dim,
        "count": len(entries),
        "metric": "cosine",
        "normalized": True,
        "rounding_decimals": args.decimals,
        "kb_path": str(kb_path),
        "kb_sha256": sha256_file(kb_path),
        "kb_entries": len(entries),
        "doc_text_max_chars": max_chars,
        "doc_text_version": KB_TEXT_VERSION,
        "max_length": args.max_length,
        "doc_text_convention": (
            f"{KB_TEXT_VERSION}: raw KB document text (no instruction): title, summary, "
            "keywords(<=20), fingerprints(<=6), excerpt(if distinct), category, commands(<=2); "
            "see common.build_kb_text"
        ),
        "query_convention": (
            "serve_embeddings.py prepends QUERY_INSTRUCTION to raw query inputs by default "
            "(auto-instruction on); inputs already starting with 'Instruct:' pass through"
        ),
        "query_instruction": QUERY_INSTRUCTION,
        "suggested_min_score": args.min_score,
        "training_config_sha256": sha256_file(training_cfg_path) if training_cfg_path else None,
        "entry_doc_hashes": entry_hashes,
        "encode_seconds": round(encode_seconds, 2),
        "reused_vectors": len(reused),
        "encoded_entries": len(pending),
    }
    write_json(meta_path, meta)
    # Also keep a small copy under scripts/fingerprint/results for reproducibility.
    write_json(RESULTS_DIR / "index_meta.json", meta)
    print(
        f"[index] wrote {len(entries)} entries dim={dim} size={total_bytes / 1024:.1f} KiB "
        f"-> {output_path} ({encode_seconds:.1f}s)"
    )
    print(f"[index] meta -> {meta_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
