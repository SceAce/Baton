#!/usr/bin/env python3
"""Shared helpers for the Baton fingerprint embedding toolchain.

Everything in this module is stdlib-only at import time; torch / transformers
are imported lazily so data preparation can run without the ML environment.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

# ---------------------------------------------------------------------------
# Paths and constants
# ---------------------------------------------------------------------------

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]

BASE_MODEL_DIR = REPO_ROOT / "models" / "fingerprint" / "base" / "Qwen3-Embedding-0.6B"
ADAPTER_DIR = REPO_ROOT / "models" / "fingerprint" / "qwen3-embedding-0.6b-ctf-lora"
MERGED_MODEL_DIR = REPO_ROOT / "models" / "fingerprint" / "qwen3-embedding-0.6b-ctf"
RESULTS_DIR = SCRIPT_DIR / "results"

DEFAULT_KB_PATH = REPO_ROOT / "data" / "knowledge" / "ctf_kb.jsonl"
LEGACY_KB_PATH = REPO_ROOT / "data" / "knowledge.jsonl"
DEFAULT_EVAL_QUERIES_PATH = REPO_ROOT / "data" / "knowledge" / "eval_queries.jsonl"
DEFAULT_DATA_DIR = REPO_ROOT / "data" / "knowledge"
DEFAULT_INDEX_PATH = DEFAULT_DATA_DIR / "embeddings.jsonl"
DEFAULT_INDEX_META_PATH = DEFAULT_DATA_DIR / "embeddings.meta.json"

# Canonical model id exposed by serve_embeddings.py and recorded in the index.
MODEL_ID = "baton-ctf-qwen3-embedding-0.6b"
BASE_MODEL_ID = "Qwen/Qwen3-Embedding-0.6B"
EMBED_DIM = 1024

# Query instruction used by Qwen3-Embedding (Apache-2.0) and during training.
# Documents / KB entries are embedded WITHOUT this prefix.
QUERY_TASK_DESCRIPTION = (
    "Given a CTF challenge file fingerprint or description, retrieve the "
    "relevant CTF technique knowledge base entry."
)
QUERY_INSTRUCTION = f"Instruct: {QUERY_TASK_DESCRIPTION}\nQuery: "

# Index serialisation settings (agreed with the Rust local_model side).
INDEX_ROUND_DECIMALS = 6
INDEX_VERSION = 1


def resolve_kb_path(explicit: Optional[str] = None) -> Path:
    """Return the KB path to use: explicit > data/knowledge/ctf_kb.jsonl > legacy."""
    if explicit:
        return Path(explicit).expanduser().resolve()
    if DEFAULT_KB_PATH.exists():
        return DEFAULT_KB_PATH
    if LEGACY_KB_PATH.exists():
        return LEGACY_KB_PATH
    return DEFAULT_KB_PATH


def resolve_data_dir(explicit: Optional[str] = None) -> Path:
    if explicit:
        return Path(explicit).expanduser().resolve()
    return DEFAULT_DATA_DIR


def resolve_model_paths(
    model: Optional[str] = None,
    adapter: Optional[str] = None,
    base_model: Optional[str] = None,
) -> Tuple[Path, Optional[Path]]:
    """Resolve (model_path, adapter_path).

    * explicit --model wins (may be a merged model dir or the base model);
    * otherwise use the merged model if it exists;
    * otherwise use base + LoRA adapter if both exist;
    * otherwise fall back to the base model (and let the caller warn).
    """
    base = Path(base_model).expanduser() if base_model else BASE_MODEL_DIR
    adapter_path = Path(adapter).expanduser() if adapter else None
    if model:
        return Path(model).expanduser(), adapter_path
    if MERGED_MODEL_DIR.exists() and (MERGED_MODEL_DIR / "config.json").exists():
        return MERGED_MODEL_DIR, None
    if ADAPTER_DIR.exists() and (ADAPTER_DIR / "adapter_config.json").exists():
        return base, ADAPTER_DIR
    return base, None


# ---------------------------------------------------------------------------
# JSON / JSONL helpers
# ---------------------------------------------------------------------------


def read_jsonl(path: Path, *, skip_invalid: bool = False) -> List[Dict[str, Any]]:
    rows: List[Dict[str, Any]] = []
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, line in enumerate(fh, 1):
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError as exc:
                if skip_invalid:
                    print(f"warning: {path}:{lineno}: invalid JSON skipped ({exc})", file=sys.stderr)
                    continue
                raise ValueError(f"{path}:{lineno}: invalid JSON: {exc}") from exc
            if not isinstance(obj, dict):
                if skip_invalid:
                    print(f"warning: {path}:{lineno}: non-object row skipped", file=sys.stderr)
                    continue
                raise ValueError(f"{path}:{lineno}: expected JSON object")
            rows.append(obj)
    return rows


def write_jsonl(path: Path, rows: Iterable[Dict[str, Any]]) -> int:
    path.parent.mkdir(parents=True, exist_ok=True)
    count = 0
    tmp = path.with_suffix(path.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(json.dumps(row, ensure_ascii=False) + "\n")
            count += 1
    os.replace(tmp, path)
    return count


def write_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(data, fh, ensure_ascii=False, indent=2, sort_keys=False)
        fh.write("\n")
    os.replace(tmp, path)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now_iso() -> str:
    import datetime as _dt

    return _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


# ---------------------------------------------------------------------------
# KB entry normalisation & text formatting
# ---------------------------------------------------------------------------

_LIST_SPLIT_RE = re.compile(r"[,，、;；\n]+")


def _as_list(value: Any) -> List[str]:
    if value is None:
        return []
    if isinstance(value, str):
        return [part.strip() for part in _LIST_SPLIT_RE.split(value) if part.strip()]
    if isinstance(value, (list, tuple)):
        out: List[str] = []
        for item in value:
            if item is None:
                continue
            if isinstance(item, str):
                item = item.strip()
            else:
                item = str(item).strip()
            if item:
                out.append(item)
        return out
    return [str(value).strip()]


def _first_str(raw: Dict[str, Any], *keys: str) -> str:
    for key in keys:
        value = raw.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return ""


def _source_urls(value: Any) -> List[str]:
    """Accept strings or {title,url} objects from the extended KB schema."""
    if value is None:
        return []
    items = value if isinstance(value, (list, tuple)) else [value]
    urls: List[str] = []
    for item in items:
        if isinstance(item, dict):
            url = _first_str(item, "url", "source")
            if url:
                urls.append(url)
        elif isinstance(item, str) and item.strip():
            urls.append(item.strip())
    return urls


def normalize_kb_entry(raw: Dict[str, Any]) -> Dict[str, Any]:
    """Normalise one KB row across the legacy and extended schemas."""
    kb_id = _first_str(raw, "id", "kb_id", "entry_id")
    if not kb_id:
        raise ValueError("KB row is missing id")
    keywords = _as_list(raw.get("keywords"))
    # Some extended rows may carry aliases; fold them into keywords for matching.
    aliases = _as_list(raw.get("aliases"))
    for alias in aliases:
        if alias not in keywords:
            keywords.append(alias)
    sources = _source_urls(raw.get("sources"))
    source = _first_str(raw, "source")
    if source and source not in sources:
        sources.insert(0, source)
    seen = set()
    dedup_sources: List[str] = []
    for item in sources:
        if item not in seen:
            seen.add(item)
            dedup_sources.append(item)
    commands = _as_list(raw.get("commands"))
    category = _first_str(raw, "category", "kind", "topic")
    return {
        "id": kb_id,
        "title": _first_str(raw, "title", "name") or kb_id,
        "summary": _first_str(raw, "summary", "description"),
        "keywords": keywords,
        "excerpt": _first_str(raw, "excerpt", "content"),
        "category": category,
        "source": source or (dedup_sources[0] if dedup_sources else ""),
        "sources": dedup_sources,
        "commands": commands,
        "fingerprints": _as_list(raw.get("fingerprints")),
        "highlights": _as_list(raw.get("highlights")),
        "tags": _as_list(raw.get("tags")),
        "language": _first_str(raw, "language"),
        "raw": raw,
    }


def load_kb_entries(path: Optional[Path] = None) -> List[Dict[str, Any]]:
    kb_path = resolve_kb_path(str(path) if path else None)
    if not kb_path.exists():
        raise FileNotFoundError(
            f"KB not found: {kb_path}. Expected data/knowledge/ctf_kb.jsonl "
            "(or pass --kb)."
        )
    raw_rows = read_jsonl(kb_path)
    entries: List[Dict[str, Any]] = []
    seen_ids = set()
    for lineno, raw in enumerate(raw_rows, 1):
        entry = normalize_kb_entry(raw)
        if entry["id"] in seen_ids:
            raise ValueError(f"{kb_path}: duplicate KB id {entry['id']!r} at row {lineno}")
        seen_ids.add(entry["id"])
        entries.append(entry)
    if not entries:
        raise ValueError(f"KB is empty: {kb_path}")
    return entries


CATEGORY_LABELS_ZH = {
    "pwn": "二进制利用",
    "web": "Web 安全",
    "reverse": "逆向工程",
    "crypto": "密码学",
    "misc": "杂项",
    "forensics": "取证与隐写",
    "osint": "开源情报",
    "blockchain": "区块链与智能合约",
    "ai-ml": "AI/ML 安全",
    "android": "Android 逆向",
}

# Keep in sync between training and index builds.
KB_TEXT_MAX_CHARS = 800
# Version of the canonical document text representation. Bump this whenever
# build_kb_text() changes its fields, order or truncation rules so incremental
# index builds and the plugin's index validation can refuse stale vectors.
KB_TEXT_VERSION = "kbtext-v1"


def build_kb_text(entry: Dict[str, Any], *, max_chars: int = KB_TEXT_MAX_CHARS) -> str:
    """Canonical KB document text embedded by build_index.py and training.

    Compact, retrieval-focused text: title, summary, deduplicated keywords,
    non-keyword fingerprint clues, excerpt (if distinct), category and up to two
    commands. Kept in sync across training, index building and evaluation.
    Never includes the kb id. V2 card fields (when/steps/verify/pitfalls/
    negative_result_checks/trap_tags) are exposed to candidates by the plugin
    and are deliberately NOT embedded here; the embedding model was trained
    with the 320-token, 800-char v1 convention above.
    """
    title = (entry.get("title") or entry["id"]).strip()
    parts: List[str] = [title]
    summary = (entry.get("summary") or "").strip()
    if summary:
        parts.append(summary)

    keywords = entry.get("keywords") or []
    seen_kw = set()
    dedup_kw: List[str] = []
    for kw in keywords:
        kw_clean = str(kw).strip()
        key = kw_clean.casefold()
        if kw_clean and key not in seen_kw:
            seen_kw.add(key)
            dedup_kw.append(kw_clean)
    if dedup_kw:
        parts.append("关键词: " + "、".join(dedup_kw[:20]))

    fingerprints = entry.get("fingerprints") or []
    title_low = title.casefold()
    dedup_fp: List[str] = []
    seen_fp = set()
    for fp in fingerprints:
        fp_clean = str(fp).strip()
        low = fp_clean.casefold()
        if not fp_clean or low.startswith("关键词:") or low == title_low or low in seen_kw:
            continue
        if low not in seen_fp:
            seen_fp.add(low)
            dedup_fp.append(fp_clean)
    if dedup_fp:
        parts.append("指纹: " + "；".join(truncate_text(fp, 100) for fp in dedup_fp[:6]))

    excerpt = (entry.get("excerpt") or "").strip()
    if excerpt and excerpt != summary:
        parts.append(truncate_text(excerpt, 240))

    category = (entry.get("category") or "").strip()
    if category:
        label = CATEGORY_LABELS_ZH.get(category)
        parts.append(f"分类: {category}" + (f" ({label})" if label else ""))

    commands = entry.get("commands") or []
    if commands:
        short_cmds = [truncate_text(str(cmd), 120) for cmd in commands[:2]]
        parts.append("命令: " + "；".join(short_cmds))

    text = "\n".join(parts).strip()
    if len(text) > max_chars:
        text = text[:max_chars].rstrip()
    return text


def format_query_text(query: str, *, apply_instruction: bool = True) -> str:
    """Format a raw fingerprint query with the Qwen3-Embedding instruction.

    Inputs that already start with ``Instruct:`` are passed through to avoid
    double-prefixing when a client applies the instruction itself.
    """
    text = (query or "").strip()
    if not apply_instruction or text.startswith("Instruct:"):
        return text
    return QUERY_INSTRUCTION + text


# ---------------------------------------------------------------------------
# Model loading and encoding (lazy torch import)
# ---------------------------------------------------------------------------


def _resolve_dtype(dtype_name: str):
    import torch

    name = (dtype_name or "float32").lower()
    if name in ("float32", "fp32", "float"):
        return torch.float32
    if name in ("bfloat16", "bf16"):
        return torch.bfloat16
    if name in ("float16", "fp16"):
        return torch.float16
    raise ValueError(f"unsupported dtype: {dtype_name}")


def load_embedding_model(
    model_path: Path,
    adapter_path: Optional[Path] = None,
    *,
    device: str = "cpu",
    dtype: str = "float32",
    merge_adapter: bool = True,
):
    """Load tokenizer + AutoModel (optionally merging a LoRA adapter).

    The Qwen3-Embedding model is a decoder (Qwen3Model); we use last-token
    pooling. ``tokenizer.padding_side`` is always forced to ``"right"`` because
    pooling gathers the final non-pad position.
    """
    import torch
    from transformers import AutoModel, AutoTokenizer

    model_dir = Path(model_path)
    tok_dir = model_dir
    if not (tok_dir / "tokenizer_config.json").exists() and adapter_path:
        tok_dir = Path(adapter_path)  # fall back if adapter dir saved tokenizer
    tokenizer = AutoTokenizer.from_pretrained(str(tok_dir), trust_remote_code=False)
    tokenizer.padding_side = "right"
    torch_dtype = _resolve_dtype(dtype)
    model = AutoModel.from_pretrained(str(model_dir), dtype=torch_dtype, trust_remote_code=False)
    if adapter_path is not None:
        from peft import PeftModel

        model = PeftModel.from_pretrained(model, str(adapter_path), is_trainable=False)
        if merge_adapter:
            model = model.merge_and_unload()
    model.to(device)
    model.eval()
    return tokenizer, model


def last_token_pool(hidden_states, attention_mask, *, left_padding: bool = False):
    """Last-token pooling compatible with Qwen3-Embedding.

    With ``left_padding=False`` (our canonical right-padding setup) each row's
    last real token is at ``attention_mask.sum(dim=1) - 1``. With left padding
    it is the final column for every row.
    """
    if left_padding:
        return hidden_states[:, -1]
    import torch

    sequence_lengths = attention_mask.sum(dim=1) - 1
    batch_size = hidden_states.shape[0]
    batch_idx = torch.arange(batch_size, device=hidden_states.device)
    return hidden_states[batch_idx, sequence_lengths]


def encode_texts(
    model,
    tokenizer,
    texts: Sequence[str],
    *,
    device: str = "cpu",
    max_length: int = 512,
    batch_size: int = 16,
    normalize: bool = True,
    show_progress: bool = False,
    sort_by_length: bool = False,
) -> "Any":
    """Encode texts into a float32 CPU tensor [N, D] (L2-normalised by default).

    With ``sort_by_length=True`` texts are grouped by character length so each
    padded batch wastes less compute; outputs are returned in the original
    order. This matters for mixed short/long query sets on CPU.
    """
    import torch
    import torch.nn.functional as F

    if not texts:
        return torch.empty((0, 0), dtype=torch.float32)
    total = len(texts)
    strings = [str(t) for t in texts]
    order = list(range(total))
    if sort_by_length:
        order.sort(key=lambda i: (len(strings[i]), i))
    chunks = []
    step = max(1, batch_size)
    iterator = range(0, total, step)
    if show_progress:
        try:
            from tqdm import tqdm

            iterator = tqdm(iterator, total=(total + step - 1) // step, desc="encode")
        except Exception:
            pass
    with torch.inference_mode():
        for start in iterator:
            batch_indices = order[start : start + step]
            batch = [strings[i] for i in batch_indices]
            encoded = tokenizer(
                batch,
                padding=True,
                truncation=True,
                max_length=max_length,
                return_tensors="pt",
            )
            encoded = {key: value.to(device) for key, value in encoded.items()}
            output = model(**encoded)
            hidden = output.last_hidden_state if hasattr(output, "last_hidden_state") else output[0]
            pooled = last_token_pool(hidden, encoded["attention_mask"])
            if normalize:
                pooled = F.normalize(pooled, p=2, dim=-1)
            chunks.append(pooled.to(dtype=torch.float32).cpu())
    result = torch.empty((total, chunks[0].shape[1]), dtype=torch.float32)
    for chunk, start in zip(chunks, range(0, total, step)):
        result[order[start : start + step]] = chunk
    return result


def cos_sim_matrix(query_emb, doc_emb):
    import torch

    return query_emb @ doc_emb.T


# ---------------------------------------------------------------------------
# Misc utilities
# ---------------------------------------------------------------------------


def setup_torch_threads(threads: Optional[int] = None) -> int:
    import torch

    if threads and threads > 0:
        torch.set_num_threads(threads)
    return torch.get_num_threads()


def normalize_whitespace(text: str) -> str:
    return re.sub(r"\s+", " ", (text or "").strip())


def truncate_text(text: str, max_chars: int) -> str:
    text = (text or "").strip()
    if len(text) <= max_chars:
        return text
    return text[:max_chars].rstrip()


if __name__ == "__main__":
    # Tiny self-check: print resolved paths and KB summary.
    kb_path = resolve_kb_path()
    print(f"repo_root={REPO_ROOT}")
    print(f"kb_path={kb_path} (exists={kb_path.exists()})")
    print(f"base_model={BASE_MODEL_DIR} (exists={BASE_MODEL_DIR.exists()})")
    print(f"model_id={MODEL_ID} dim={EMBED_DIM}")
