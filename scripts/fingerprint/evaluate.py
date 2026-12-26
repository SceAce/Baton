#!/usr/bin/env python3
"""Evaluate the fine-tuned fingerprint embedding model against baselines.

Compares, on the same KB and query splits:
  * fine-tuned model (merged model, or base + LoRA adapter, or precomputed index)
  * Qwen3-Embedding-0.6B base model (same prompt convention)
  * keyword baseline (explicit KB keywords substring coverage)
  * TF-IDF lexical baseline (ASCII words + CJK bigrams)

Reports Top-1 / Top-3 / Top-5 / MRR for positive queries; score-threshold
abstention (rejection rate on OOD/ambiguous negatives, acceptance rate on
positives, FPR, precision) calibrated on dev and measured on test; per query
type breakdown; and optional external eval_queries.jsonl results.

Outputs:
  scripts/fingerprint/results/eval_metrics.json
  scripts/fingerprint/results/eval_report.md
"""
from __future__ import annotations

import argparse
import gc
import json
import math
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    BASE_MODEL_DIR,
    BASE_MODEL_ID,
    DEFAULT_INDEX_META_PATH,
    DEFAULT_INDEX_PATH,
    EMBED_DIM,
    MODEL_ID,
    QUERY_INSTRUCTION,
    RESULTS_DIR,
    KB_TEXT_MAX_CHARS,
    KB_TEXT_VERSION,
    build_kb_text,
    encode_texts,
    format_query_text,
    load_embedding_model,
    load_kb_entries,
    normalize_whitespace,
    read_jsonl,
    resolve_kb_path,
    resolve_model_paths,
    sha256_file,
    sha256_text,
    setup_torch_threads,
    utc_now_iso,
    write_json,
)

# ---------------------------------------------------------------------------
# Data loading
# ---------------------------------------------------------------------------


def load_split_rows(path: Path) -> List[Dict[str, Any]]:
    if not path.exists():
        raise SystemExit(f"split file not found: {path} (run prepare_dataset.py first)")
    rows: List[Dict[str, Any]] = []
    for row in read_jsonl(path):
        query = row.get("query")
        if not isinstance(query, str) or not query.strip():
            continue
        target = row.get("target_kb_id")
        is_neg = bool(row.get("is_negative")) or target is None
        if not is_neg and not isinstance(target, str):
            continue
        rows.append(row)
    return rows


def split_pos_neg(rows: List[Dict[str, Any]]) -> Tuple[List[Dict[str, Any]], List[Dict[str, Any]]]:
    pos = [r for r in rows if not r.get("is_negative") and r.get("target_kb_id")]
    neg = [r for r in rows if r.get("is_negative") or not r.get("target_kb_id")]
    return pos, neg


# ---------------------------------------------------------------------------
# Score matrix helpers
# ---------------------------------------------------------------------------


def evaluate_predictions(
    scores: "Any",
    rows: List[Dict[str, Any]],
    kb_ids: List[str],
    row_indices: Dict[int, int],
) -> Dict[str, Any]:
    """Compute retrieval stats for all rows given a [n_queries, n_kb] score matrix."""
    import numpy as np

    positive_rows: List[Dict[str, Any]] = []
    negative_rows: List[Dict[str, Any]] = []
    kb_id_to_idx = {kid: i for i, kid in enumerate(kb_ids)}
    for row in rows:
        idx = row_indices[id(row)]
        row_scores = scores[idx]
        order = np.argsort(-row_scores, kind="stable")
        top1_idx = int(order[0])
        top1_id = kb_ids[top1_idx]
        top1_score = float(row_scores[top1_idx])
        second_score = float(row_scores[int(order[1])]) if len(order) > 1 else top1_score
        item: Dict[str, Any] = {
            "query": row.get("query", ""),
            "query_type": row.get("query_type", "unknown"),
            "top1_kb_id": top1_id,
            "top1_score": top1_score,
            "second_score": second_score,
            "margin": top1_score - second_score,
            "target_kb_id": row.get("target_kb_id"),
        }
        if row.get("is_negative") or not row.get("target_kb_id"):
            item["negative_type"] = row.get("negative_type", "unknown")
            negative_rows.append(item)
        else:
            target = row["target_kb_id"]
            target_idx = kb_id_to_idx.get(target)
            if target_idx is None:
                item["rank"] = None
                item["target_score"] = None
                item["top1_correct"] = False
            else:
                target_score = float(row_scores[target_idx])
                rank = int(np.sum(row_scores > target_score + 1e-12)) + 1
                item["rank"] = rank
                item["target_score"] = target_score
                item["top1_correct"] = top1_id == target
            positive_rows.append(item)

    def _summary(items: List[Dict[str, Any]]) -> Dict[str, Any]:
        n = len(items)
        if n == 0:
            return {"count": 0}
        ranks = [it["rank"] for it in items if it.get("rank") is not None]
        top1 = sum(1 for r in ranks if r == 1) / n
        top3 = sum(1 for r in ranks if r <= 3) / n
        top5 = sum(1 for r in ranks if r <= 5) / n
        mrr = sum(1.0 / r for r in ranks) / n
        target_scores = [it["target_score"] for it in items if it.get("target_score") is not None]
        top1_scores = [it["top1_score"] for it in items]
        return {
            "count": n,
            "top1": round(top1, 4),
            "top3": round(top3, 4),
            "top5": round(top5, 4),
            "mrr": round(mrr, 4),
            "mean_target_score": round(float(sum(target_scores) / len(target_scores)), 4) if target_scores else None,
            "mean_top1_score": round(float(sum(top1_scores) / len(top1_scores)), 4),
            "top1_score_min": round(min(top1_scores), 4),
            "top1_score_median": round(sorted(top1_scores)[len(top1_scores) // 2], 4),
            "top1_score_max": round(max(top1_scores), 4),
        }

    per_type: Dict[str, Dict[str, Any]] = {}
    by_type: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for it in positive_rows:
        by_type[it["query_type"]].append(it)
    for qtype in sorted(by_type):
        per_type[qtype] = _summary(by_type[qtype])

    neg_by_type: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for it in negative_rows:
        neg_by_type[it["negative_type"]].append(it)
    neg_summary: Dict[str, Any] = {}
    for ntype in sorted(neg_by_type):
        items = neg_by_type[ntype]
        scores = [it["top1_score"] for it in items]
        top_ids = Counter(it["top1_kb_id"] for it in items)
        neg_summary[ntype] = {
            "count": len(items),
            "mean_top1_score": round(sum(scores) / len(scores), 4),
            "max_top1_score": round(max(scores), 4),
            "min_top1_score": round(min(scores), 4),
            "top_kb_ids": dict(top_ids.most_common(5)),
        }
    return {
        "positive": _summary(positive_rows),
        "negative": {
            "count": len(negative_rows),
            "by_type": neg_summary,
            "top1_score_values": [round(it["top1_score"], 4) for it in negative_rows],
        },
        "per_query_type": per_type,
        "positives": positive_rows,
        "negatives": negative_rows,
    }


# ---------------------------------------------------------------------------
# Threshold calibration & abstention metrics
# ---------------------------------------------------------------------------


def _scores_for_threshold(results: Dict[str, Any]) -> Tuple[List[float], List[float], List[Tuple[str, float]]]:
    pos = [it["top1_score"] for it in results["positives"] if it.get("rank") is not None]
    negs: List[Tuple[str, float]] = [
        (it.get("negative_type", "unknown"), it["top1_score"]) for it in results["negatives"]
    ]
    return pos, [s for _, s in negs], negs


def _threshold_metrics(
    threshold: float,
    pos_items: List[Dict[str, Any]],
    neg_items: List[Dict[str, Any]],
) -> Dict[str, Any]:
    n_pos = len(pos_items)
    n_neg = len(neg_items)
    accepted_pos = [it for it in pos_items if it["top1_score"] >= threshold]
    rejected_pos = n_pos - len(accepted_pos)
    correct_accepted = sum(1 for it in accepted_pos if it["top1_correct"])
    accepted_neg = [it for it in neg_items if it["top1_score"] >= threshold]
    tp = n_pos - rejected_pos
    fp = len(accepted_neg)
    fn = rejected_pos
    tn = n_neg - fp
    tpr = tp / n_pos if n_pos else 0.0
    tnr = tn / n_neg if n_neg else 0.0
    fpr = fp / n_neg if n_neg else 0.0
    precision = tp / (tp + fp) if (tp + fp) else 0.0
    recall = tpr
    f1 = (2 * precision * recall / (precision + recall)) if (precision + recall) else 0.0
    balanced_acc = 0.5 * (tpr + tnr) if n_neg else tpr
    ood = [it for it in neg_items if it.get("negative_type") == "ood"]
    amb = [it for it in neg_items if it.get("negative_type") != "ood"]
    fpr_ood = sum(1 for it in ood if it["top1_score"] >= threshold) / len(ood) if ood else 0.0
    fpr_amb = sum(1 for it in amb if it["top1_score"] >= threshold) / len(amb) if amb else 0.0
    return {
        "threshold": round(float(threshold), 4),
        "positive_acceptance_rate": round(tpr, 4),
        "positive_rejection_rate": round(fn / n_pos, 4) if n_pos else 0.0,
        "top1_correct_accept_rate": round(correct_accepted / n_pos, 4) if n_pos else 0.0,
        "accepted_top1_precision": round(correct_accepted / len(accepted_pos), 4) if accepted_pos else 0.0,
        "negative_rejection_rate": round(tnr, 4),
        "negative_accept_rate_fpr": round(fpr, 4),
        "ood_rejection_rate": round(1.0 - fpr_ood, 4),
        "ambiguous_rejection_rate": round(1.0 - fpr_amb, 4),
        "ood_fpr": round(fpr_ood, 4),
        "ambiguous_fpr": round(fpr_amb, 4),
        "precision": round(precision, 4),
        "recall": round(recall, 4),
        "f1": round(f1, 4),
        "balanced_accuracy": round(balanced_acc, 4),
        "confusion": {"tp": tp, "fp": fp, "fn": fn, "tn": tn},
        "n_pos": n_pos,
        "n_neg": n_neg,
    }


def calibrate_threshold(
    dev_results: Dict[str, Any], test_results: Optional[Dict[str, Any]] = None
) -> Dict[str, Any]:
    pos_items = [it for it in dev_results["positives"] if it.get("rank") is not None]
    neg_items = dev_results["negatives"]
    all_scores = sorted({round(it["top1_score"], 6) for it in pos_items + neg_items})
    if not all_scores:
        return {"threshold": 0.0, "fpr5_threshold": 0.0}
    # Midpoint grid at 4-decimal resolution plus boundaries.
    candidates = {0.0, 1.0}
    if len(all_scores) == 1:
        candidates.add(round(all_scores[0], 4))
    for a, b in zip(all_scores, all_scores[1:]):
        candidates.add(round((a + b) / 2.0, 4))
    candidates.add(round(min(all_scores) - 0.01, 4))
    candidates.add(round(max(all_scores) + 0.01, 4))
    grid = sorted(candidates)

    rows = []
    for t in grid:
        m = _threshold_metrics(t, pos_items, neg_items)
        rows.append(m)

    # Objective: balanced accuracy (equal weight to accepting reachable queries
    # and rejecting no-match queries). Tie-break: higher F1, then higher FPR? use
    # higher threshold (more conservative) only after F1 tie.
    best = sorted(
        rows,
        key=lambda m: (-m["balanced_accuracy"], -m["f1"], m["negative_accept_rate_fpr"], m["threshold"]),
    )[0]
    balanced_threshold = best["threshold"]

    # Conservative threshold: retain highest positive acceptance with dev FPR <= 0.05,
    # using all negatives (ood + ambiguous). If unattainable, raise threshold.
    fpr5_candidates = [m for m in rows if m["negative_accept_rate_fpr"] <= 0.05]
    if fpr5_candidates:
        fpr5 = sorted(
            fpr5_candidates,
            key=lambda m: (-m["positive_acceptance_rate"], m["negative_accept_rate_fpr"], m["threshold"]),
        )[0]
    else:
        max_neg = max(it["top1_score"] for it in neg_items)
        t = round(min(1.0, max_neg + 0.001), 4)
        fpr5 = _threshold_metrics(t, pos_items, neg_items)

    out: Dict[str, Any] = {
        "method": "max balanced_accuracy on dev (positive top1_score >= threshold vs negative top1_score >= threshold)",
        "balanced": {
            "threshold": balanced_threshold,
            "dev": best,
        },
        "fpr5": {
            "threshold": fpr5["threshold"],
            "dev": fpr5,
        },
        "dev_positive_score_stats": score_stats([it["top1_score"] for it in pos_items]),
        "dev_negative_score_stats": score_stats([it["top1_score"] for it in neg_items]),
        "dev_positive_score_values": sorted(round(it["top1_score"], 4) for it in pos_items),
        "dev_negative_score_values": sorted(round(it["top1_score"], 4) for it in neg_items),
    }
    if test_results is not None:
        test_pos = [it for it in test_results["positives"] if it.get("rank") is not None]
        test_neg = test_results["negatives"]
        out["balanced"]["test"] = _threshold_metrics(balanced_threshold, test_pos, test_neg)
        out["fpr5"]["test"] = _threshold_metrics(fpr5["threshold"], test_pos, test_neg)
    return out


def score_stats(scores: List[float]) -> Dict[str, Any]:
    if not scores:
        return {"count": 0}
    ordered = sorted(scores)
    n = len(ordered)

    def pct(p: float) -> float:
        idx = min(n - 1, max(0, int(round(p * (n - 1)))))
        return round(ordered[idx], 4)

    return {
        "count": n,
        "min": round(ordered[0], 4),
        "p10": pct(0.10),
        "p25": pct(0.25),
        "median": pct(0.50),
        "p75": pct(0.75),
        "p90": pct(0.90),
        "max": round(ordered[-1], 4),
        "mean": round(sum(ordered) / n, 4),
    }


# ---------------------------------------------------------------------------
# Baselines
# ---------------------------------------------------------------------------


def keyword_score_matrix(
    queries: Sequence[str], entries: List[Dict[str, Any]]
) -> "Any":
    """Keyword baseline: matched explicit keyword characters, squashed to [0,1)."""
    import numpy as np

    kw_lists = []
    for entry in entries:
        kws = [kw.strip().lower() for kw in entry.get("keywords", []) if kw and kw.strip()]
        # De-duplicate; drop super-short single-character tokens that cause noise.
        kws = sorted({kw for kw in kws if len(kw) >= 2}, key=len, reverse=True)
        kw_lists.append(kws)
    scores = np.zeros((len(queries), len(entries)), dtype=np.float64)
    for qi, query in enumerate(queries):
        q = query.lower()
        for ei, kws in enumerate(kw_lists):
            matched = set()
            matched_chars = 0
            for kw in kws:
                if kw in q and not any(kw in longer for longer in matched if longer != kw):
                    matched.add(kw)
                    matched_chars += len(kw)
            if matched_chars > 0:
                scores[qi, ei] = 1.0 - math.exp(-matched_chars / 12.0)
    return scores


def tokenize_lexical(text: str) -> List[str]:
    import re as _re

    low = (text or "").lower()
    words = _re.findall(r"[a-z0-9_+#.-]{2,}", low)
    cjk = _re.findall(r"[\u4e00-\u9fff]", low)
    bigrams = [cjk[i] + cjk[i + 1] for i in range(len(cjk) - 1)]
    return words + bigrams


def tfidf_score_matrix(
    queries: Sequence[str], doc_texts: Sequence[str]
) -> "Any":
    import numpy as np

    n_docs = len(doc_texts)
    doc_tfs: List[Dict[str, int]] = []
    df: Counter = Counter()
    for text in doc_texts:
        tokens = tokenize_lexical(text)
        tf = Counter(tokens)
        doc_tfs.append(tf)
        for tok in tf:
            df[tok] += 1
    idf = {tok: math.log((1 + n_docs) / (1 + count)) + 1.0 for tok, count in df.items()}
    doc_vecs: List[Dict[str, float]] = []
    for tf in doc_tfs:
        vec: Dict[str, float] = {}
        norm_sq = 0.0
        for tok, count in tf.items():
            weight = (1.0 + math.log(count)) * idf[tok]
            vec[tok] = weight
            norm_sq += weight * weight
        norm = math.sqrt(norm_sq)
        if norm > 0:
            for tok in vec:
                vec[tok] /= norm
        doc_vecs.append(vec)
    scores = np.zeros((len(queries), n_docs), dtype=np.float64)
    for qi, query in enumerate(queries):
        q_tokens = Counter(tokenize_lexical(query))
        q_vec: Dict[str, float] = {}
        norm_sq = 0.0
        for tok, count in q_tokens.items():
            if tok not in idf:
                continue
            weight = (1.0 + math.log(count)) * idf[tok]
            q_vec[tok] = weight
            norm_sq += weight * weight
        if norm_sq <= 0:
            continue
        norm = math.sqrt(norm_sq)
        for tok in q_vec:
            q_vec[tok] /= norm
        for di, dvec in enumerate(doc_vecs):
            total = 0.0
            for tok, weight in q_vec.items():
                dweight = dvec.get(tok)
                if dweight is not None:
                    total += weight * dweight
            scores[qi, di] = total
    return scores


# ---------------------------------------------------------------------------
# Model embedding
# ---------------------------------------------------------------------------


def resolve_device(requested: str) -> str:
    import torch

    if requested == "cpu":
        return "cpu"
    if requested == "cuda":
        if not torch.cuda.is_available():
            raise SystemExit("CUDA requested but not available")
        return "cuda"
    return "cuda" if torch.cuda.is_available() else "cpu"


def model_signature(model_path: Path, adapter_path: Optional[Path]) -> str:
    parts = [str(model_path.resolve())]
    for candidate in (
        model_path / "model.safetensors",
        model_path / "pytorch_model.bin",
        adapter_path / "adapter_model.safetensors" if adapter_path else None,
        adapter_path / "adapter_model.bin" if adapter_path else None,
    ):
        if candidate and candidate.exists():
            stat = candidate.stat()
            parts.append(f"{candidate.name}:{stat.st_size}:{stat.st_mtime_ns}")
    return "|".join(parts)


def load_or_encode_docs(
    *,
    label: str,
    model_path: Path,
    adapter_path: Optional[Path],
    doc_texts: List[str],
    kb_sha: str,
    device: str,
    max_length: int,
    max_chars: int,
    threads: int,
    batch_size: int,
    cache_dir: Optional[Path],
    use_index_path: Optional[Path],
    use_index_meta_path: Optional[Path],
    index_kb_ids: Optional[List[str]] = None,
) -> "Any":
    import numpy as np
    import torch

    kb_ids = index_kb_ids or []
    # Prefer a validated precomputed index for the fine-tuned model.
    if use_index_path and use_index_path.exists():
        valid = True
        meta: Dict[str, Any] = {}
        if use_index_meta_path and use_index_meta_path.exists():
            try:
                meta = json.loads(use_index_meta_path.read_text(encoding="utf-8"))
            except Exception:
                meta = {}
            if meta.get("kb_sha256") and meta["kb_sha256"] != kb_sha:
                valid = False
            if meta.get("doc_text_version") and meta["doc_text_version"] != KB_TEXT_VERSION:
                valid = False
            if meta.get("max_length") and int(meta["max_length"]) != max_length:
                valid = False
            if meta.get("doc_text_max_chars") and int(meta["doc_text_max_chars"]) != max_chars:
                valid = False
            hashes = meta.get("entry_doc_hashes")
            if isinstance(hashes, dict) and len(hashes) == len(doc_texts):
                for i, kb_id in enumerate(kb_ids):
                    if hashes.get(kb_id) != sha256_text(doc_texts[i]):
                        valid = False
                        break
            if meta.get("index_sha256") and meta["index_sha256"] != sha256_file(use_index_path):
                valid = False
        rows = []
        if valid:
            try:
                for line in use_index_path.read_text(encoding="utf-8").splitlines():
                    line = line.strip()
                    if not line:
                        continue
                    rows.append(json.loads(line))
            except Exception:
                rows = []
                valid = False
        if valid and len(rows) == len(kb_ids):
            parsed_ids = [str(r.get("kb_id")) for r in rows]
            if parsed_ids == kb_ids and all(
                isinstance(r.get("vector"), list) and len(r["vector"]) == EMBED_DIM for r in rows
            ):
                matrix = np.asarray([r["vector"] for r in rows], dtype=np.float64)
                print(f"[eval] {label}: using precomputed index {use_index_path} ({matrix.shape})")
                return matrix
            print(f"[eval] {label}: index ids/shape do not match KB, re-encoding")
        elif use_index_path:
            print(f"[eval] {label}: index stale/invalid, re-encoding")

    cache_path: Optional[Path] = None
    if cache_dir is not None:
        cache_dir.mkdir(parents=True, exist_ok=True)
        key = sha256_text(
            "|".join(
                [
                    label,
                    model_signature(model_path, adapter_path),
                    kb_sha,
                    str(max_length),
                    str(max_chars),
                    sha256_text("\n".join(doc_texts)),
                ]
            )
        )[:20]
        cache_path = cache_dir / f"docs_{label}_{key}.npy"
        if cache_path.exists():
            try:
                matrix = np.load(cache_path)
                if matrix.shape == (len(doc_texts), EMBED_DIM):
                    print(f"[eval] {label}: loaded doc embeddings from cache {cache_path.name}")
                    return matrix
            except Exception:
                pass

    t0 = time.time()
    tokenizer, model = load_embedding_model(
        model_path, adapter_path=adapter_path, device=device, dtype="float32", merge_adapter=True
    )
    embeddings = encode_texts(
        model,
        tokenizer,
        doc_texts,
        device=device,
        max_length=max_length,
        batch_size=batch_size,
        normalize=True,
        show_progress=True,
        sort_by_length=True,
    )
    matrix = embeddings.numpy().astype(np.float64)
    print(f"[eval] {label}: encoded {len(doc_texts)} docs in {time.time() - t0:.1f}s shape={matrix.shape}")
    if cache_path is not None:
        try:
            np.save(cache_path, matrix.astype(np.float32))
        except Exception:
            pass
    del model
    gc.collect()
    return matrix


def encode_query_matrix(
    *,
    label: str,
    model_path: Path,
    adapter_path: Optional[Path],
    queries: List[str],
    device: str,
    max_length: int,
    batch_size: int,
    auto_instruction: bool,
    cache_dir: Optional[Path] = None,
) -> "Any":
    import numpy as np

    formatted = [format_query_text(q, apply_instruction=auto_instruction) for q in queries]
    cache_path: Optional[Path] = None
    if cache_dir is not None:
        cache_dir.mkdir(parents=True, exist_ok=True)
        key = sha256_text(
            "|".join(
                [
                    "queries",
                    label,
                    model_signature(model_path, adapter_path),
                    str(max_length),
                    str(auto_instruction),
                    QUERY_INSTRUCTION,
                    sha256_text("\x00".join(formatted)),
                ]
            )
        )[:20]
        cache_path = cache_dir / f"queries_{label}_{key}.npy"
        if cache_path.exists():
            try:
                matrix = np.load(cache_path)
                if matrix.shape == (len(queries), EMBED_DIM):
                    print(f"[eval] {label}: loaded query embeddings from cache {cache_path.name}")
                    return matrix.astype(np.float64)
            except Exception:
                pass
    tokenizer, model = load_embedding_model(
        model_path, adapter_path=adapter_path, device=device, dtype="float32", merge_adapter=True
    )
    t0 = time.time()
    embeddings = encode_texts(
        model,
        tokenizer,
        formatted,
        device=device,
        max_length=max_length,
        batch_size=batch_size,
        normalize=True,
        show_progress=False,
        sort_by_length=True,
    )
    matrix = embeddings.numpy().astype(np.float64)
    print(f"[eval] {label}: encoded {len(queries)} queries in {time.time() - t0:.1f}s")
    if cache_path is not None:
        try:
            np.save(cache_path, matrix.astype(np.float32))
        except Exception:
            pass
    del model
    gc.collect()
    return matrix


# ---------------------------------------------------------------------------
# Report rendering
# ---------------------------------------------------------------------------


def fmt_pct(value: Optional[float]) -> str:
    if value is None:
        return "n/a"
    return f"{100.0 * value:.1f}%"


def fmt_num(value: Optional[float], digits: int = 4) -> str:
    if value is None:
        return "n/a"
    return f"{value:.{digits}f}"


def build_markdown(report: Dict[str, Any]) -> str:
    meta = report["metadata"]
    data = report["dataset"]
    methods = report["methods"]
    lines: List[str] = []
    lines.append("# Baton 指纹嵌入模型评测报告")
    lines.append("")
    lines.append(f"- 生成时间：{meta['created_at']}")
    lines.append(f"- 知识库：`{meta['kb_path']}`（{meta['kb_entries']} 条，sha256 `{meta['kb_sha256'][:16]}…`）")
    lines.append(f"- 基础模型：`{meta['base_model_id']}`（Apache-2.0）；微调模型 ID：`{meta['model_id']}`")
    lines.append(f"- 查询模板：`{QUERY_INSTRUCTION.strip()}`")
    lines.append(f"- 索引/文档向量：无 instruction 前缀，L2 归一化；评测 `max_length={meta['max_length']}`，文档最多 {meta['doc_text_max_chars']} 字符")
    lines.append(f"- 训练数据：`{meta['train_file']}`；切分按 KB 条目，test 条目在训练中不可见")
    lines.append("")
    lines.append("## 1. 数据集")
    lines.append("")
    lines.append("| 集合 | 正例 | 负例 (OOD / ambiguous) | 说明 |")
    lines.append("| --- | ---: | ---: | --- |")
    for split in ("dev", "test"):
        s = data[split]
        lines.append(
            f"| {split} | {s['positive']} | {s['negative']} ({s.get('ood', 0)} / {s.get('ambiguous', 0)}) | "
            f"query types: {', '.join(f'{k}={v}' for k, v in sorted(s['query_types'].items()))} |"
        )
    ext = data.get("external", {})
    if ext.get("present"):
        lines.append(
            f"| external eval_queries | {ext.get('positive', 0)} | {ext.get('negative', 0)} | "
            f"targets by split: {ext.get('by_target_split', {})} |"
        )
    lines.append("")
    lines.append("## 2. 测试集检索指标（test，目标条目在训练中不可见）")
    lines.append("")
    lines.append("| 方法 | Top-1 | Top-3 | Top-5 | MRR | 正例 top1 分数均值 | 负例 top1 分数均值 |")
    lines.append("| --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    order = ["finetuned", "base", "keyword", "tfidf"]
    for key in order:
        if key not in methods:
            continue
        m = methods[key]
        p = m["test"]["positive"]
        neg = m["test"]["negative"]
        neg_mean = neg.get("top1_score_mean")
        if neg_mean is None:
            neg_scores = neg.get("top1_score_values", [])
            neg_mean = sum(neg_scores) / len(neg_scores) if neg_scores else None
        lines.append(
            f"| {m['label']} | {fmt_pct(p.get('top1'))} | {fmt_pct(p.get('top3'))} | {fmt_pct(p.get('top5'))} | "
            f"{fmt_num(p.get('mrr'))} | {fmt_num(p.get('mean_top1_score'))} | {fmt_num(neg_mean)} |"
        )
    lines.append("")
    if "base" in methods and "finetuned" in methods:
        fp = methods["finetuned"]["test"]["positive"]
        bp = methods["base"]["test"]["positive"]
        lines.append("### 微调 vs 基座（test）")
        lines.append("")
        lines.append(
            f"- Top-1：{fmt_pct(bp.get('top1'))} → {fmt_pct(fp.get('top1'))} "
            f"({(fp.get('top1', 0) - bp.get('top1', 0)) * 100:+.1f} 个百分点)"
        )
        lines.append(
            f"- Top-3：{fmt_pct(bp.get('top3'))} → {fmt_pct(fp.get('top3'))} "
            f"({(fp.get('top3', 0) - bp.get('top3', 0)) * 100:+.1f} 个百分点)"
        )
        lines.append(
            f"- MRR：{fmt_num(bp.get('mrr'))} → {fmt_num(fp.get('mrr'))} "
            f"({fp.get('mrr', 0) - bp.get('mrr', 0):+.4f})"
        )
        lines.append("")

    lines.append("## 3. 阈值校准（dev 校准 → test 验证）")
    lines.append("")
    lines.append(
        "阈值作用于 top-1 余弦分数：分数 ≥ 阈值才返回候选，否则拒识（空结果）。"
        "`balanced` 取 dev 上平衡准确率最高的阈值；`fpr5` 为 dev 负例误接受率 ≤ 5% 下正例接受率最高的阈值。"
    )
    lines.append("")
    lines.append("| 方法 | 阈值策略 | 阈值 | dev 正例接受率 | dev 负例拒识率 | test 正例接受率 | test 正确接受率 | test 负例拒识率 | test OOD 拒识率 | test ambiguous 拒识率 | 返回候选精确率 |")
    lines.append("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for key in order:
        if key not in methods:
            continue
        m = methods[key]
        cal = m["calibration"]
        for strat in ("balanced", "fpr5"):
            if strat not in cal:
                continue
            dev = cal[strat]["dev"]
            test = cal[strat].get("test", {})
            lines.append(
                f"| {m['label']} | {strat} | {cal[strat]['threshold']:.3f} | "
                f"{fmt_pct(dev.get('positive_acceptance_rate'))} | {fmt_pct(dev.get('negative_rejection_rate'))} | "
                f"{fmt_pct(test.get('positive_acceptance_rate'))} | {fmt_pct(test.get('top1_correct_accept_rate'))} | "
                f"{fmt_pct(test.get('negative_rejection_rate'))} | {fmt_pct(test.get('ood_rejection_rate'))} | "
                f"{fmt_pct(test.get('ambiguous_rejection_rate'))} | {fmt_pct(test.get('accepted_top1_precision'))} |"
            )
    lines.append("")
    rec = report.get("recommendation", {})
    lines.append("### 建议配置")
    lines.append("")
    lines.append(f"- 推荐 `BATON_FINGERPRINT_MODEL={meta['model_id']}`")
    lines.append(f"- 推荐 `BATON_FINGERPRINT_INDEX={meta['index_path']}`（若索引已构建）")
    lines.append(f"- 服务端点：`http://127.0.0.1:8090`（`serve_embeddings.py` 默认自动加查询 instruction）")
    lines.append(
        f"- 推荐 `BATON_FINGERPRINT_MIN_SCORE={rec.get('balanced_threshold')}`（dev 平衡准确率最优）；"
        f"更保守可用 `{rec.get('fpr5_threshold')}`（dev FPR ≤ 5%）；"
        f"默认本地 `min_score=0.28` 对余弦模型通常偏低，建议显式设置。"
    )
    lines.append("")
    if rec.get("notes"):
        for note in rec["notes"]:
            lines.append(f"- {note}")
        lines.append("")

    lines.append("## 4. 按查询类型（test，Top-1 / Top-3 / MRR / 数量）")
    lines.append("")
    qtypes = sorted(
        set(methods.get("finetuned", {}).get("test", {}).get("per_query_type", {}).keys())
        | set(methods.get("base", {}).get("test", {}).get("per_query_type", {}).keys())
    )
    if qtypes:
        lines.append("| 查询类型 | 微调 Top-1 | 微调 Top-3 | 微调 MRR | 基座 Top-1 | 基座 Top-3 | 基座 MRR | 数量 |")
        lines.append("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
        for qt in qtypes:
            f = methods.get("finetuned", {}).get("test", {}).get("per_query_type", {}).get(qt, {})
            b = methods.get("base", {}).get("test", {}).get("per_query_type", {}).get(qt, {})
            lines.append(
                f"| {qt} | {fmt_pct(f.get('top1'))} | {fmt_pct(f.get('top3'))} | {fmt_num(f.get('mrr'))} | "
                f"{fmt_pct(b.get('top1'))} | {fmt_pct(b.get('top3'))} | {fmt_num(b.get('mrr'))} | {f.get('count', b.get('count', 0))} |"
            )
        lines.append("")

    lines.append("## 5. 负例（未命中）分数分布")
    lines.append("")
    lines.append("| 方法 | 负例类型 | 数量 | 均值 | 最大 | 最小 | 最常见误匹配 kb_id |")
    lines.append("| --- | --- | ---: | ---: | ---: | ---: | --- |")
    for key in ("finetuned", "base"):
        if key not in methods:
            continue
        neg = methods[key]["test"]["negative"]
        for ntype, stats in sorted(neg.get("by_type", {}).items()):
            common = ", ".join(f"{k}({v})" for k, v in list(stats.get("top_kb_ids", {}).items())[:3])
            lines.append(
                f"| {methods[key]['label']} | {ntype} | {stats['count']} | {fmt_num(stats.get('mean_top1_score'))} | "
                f"{fmt_num(stats.get('max_top1_score'))} | {fmt_num(stats.get('min_top1_score'))} | {common} |"
            )
    lines.append("")

    ext_report = report.get("external_eval")
    if ext_report and ext_report.get("present"):
        lines.append("## 6. 外部 eval_queries.jsonl 评测")
        lines.append("")
        lines.append(f"- 文件：`{ext_report['path']}`，保留 {ext_report['count']} 条（来源统计：{ext_report.get('by_split', {})}）。")
        lines.append("")
        lines.append("| 方法 | 子集 | 数量 | Top-1 | Top-3 | MRR |")
        lines.append("| --- | --- | ---: | ---: | ---: | ---: |")
        for key in ("finetuned", "base", "keyword", "tfidf"):
            if key not in ext_report.get("methods", {}):
                continue
            item = ext_report["methods"][key]
            for subset, sub in [("all", item["all"])] + sorted(item.get("by_split", {}).items()):
                lines.append(
                    f"| {methods[key]['label']} | {subset} | {sub.get('count', 0)} | {fmt_pct(sub.get('top1'))} | "
                    f"{fmt_pct(sub.get('top3'))} | {fmt_num(sub.get('mrr'))} |"
                )
        lines.append("")

    errors = report.get("error_analysis", {})
    lines.append("## 7. 微调模型 test 错误样例（Top-1 未命中）")
    lines.append("")
    if errors:
        lines.append("| 查询类型 | 目标 kb_id | 预测 kb_id | 目标分数 | 预测分数 | 查询片段 |")
        lines.append("| --- | --- | --- | ---: | ---: | --- |")
        for item in errors[:15]:
            q = item["query"].replace("\n", " ⏎ ").replace("|", "\\|")
            if len(q) > 100:
                q = q[:97] + "…"
            lines.append(
                f"| {item['query_type']} | {item['target_kb_id']} | {item['top1_kb_id']} | "
                f"{fmt_num(item['target_score'])} | {fmt_num(item['top1_score'])} | {q} |"
            )
    else:
        lines.append("无（test 全部 Top-1 命中）。")
    lines.append("")
    lines.append("## 8. 复现与说明")
    lines.append("")
    lines.append("- 复现命令见 `scripts/fingerprint/README.md`；`seed` 固定为数据集生成时的配置。")
    lines.append("- 索引向量四舍五入到 6 位小数，余弦相似度在 Rust 侧计算；查询向量由 `serve_embeddings.py` 同样取 6 位小数。")
    lines.append("- 阈值结论来自合成数据；接入真实题目后建议用实际指纹日志复核 `min_score`。")
    lines.append("")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kb", default=None)
    parser.add_argument("--data-dir", default=None)
    parser.add_argument("--dev-file", default=None)
    parser.add_argument("--test-file", default=None)
    parser.add_argument("--external-file", default=None)
    parser.add_argument("--index", default=str(DEFAULT_INDEX_PATH))
    parser.add_argument("--index-meta", default=str(DEFAULT_INDEX_META_PATH))
    parser.add_argument("--model", default=None, help="merged model dir (default resolve_model_paths)")
    parser.add_argument("--adapter", default=None)
    parser.add_argument("--base-model", default=str(BASE_MODEL_DIR))
    parser.add_argument("--model-name", default=MODEL_ID)
    parser.add_argument("--skip-base", action="store_true")
    parser.add_argument("--skip-baselines", action="store_true")
    parser.add_argument("--no-index", action="store_true", help="do not use precomputed embeddings.jsonl")
    parser.add_argument("--max-length", type=int, default=320)
    parser.add_argument("--max-chars", type=int, default=None)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--device", choices=["auto", "cpu", "cuda"], default="auto")
    parser.add_argument("--threads", type=int, default=0)
    parser.add_argument("--out-json", default=str(RESULTS_DIR / "eval_metrics.json"))
    parser.add_argument("--out-md", default=str(RESULTS_DIR / "eval_report.md"))
    parser.add_argument("--error-limit", type=int, default=20)
    args = parser.parse_args(argv)

    import numpy as np

    t_start = time.time()
    kb_path = resolve_kb_path(args.kb)
    entries = load_kb_entries(kb_path)
    kb_ids = [e["id"] for e in entries]
    kb_by_id = {e["id"]: e for e in entries}
    data_dir = Path(args.data_dir).expanduser() if args.data_dir else kb_path.parent
    dev_path = Path(args.dev_file).expanduser() if args.dev_file else data_dir / "fp_dev.jsonl"
    test_path = Path(args.test_file).expanduser() if args.test_file else data_dir / "fp_test.jsonl"
    external_path = Path(args.external_file).expanduser() if args.external_file else data_dir / "fp_eval_external.jsonl"
    max_chars = args.max_chars or KB_TEXT_MAX_CHARS
    device = resolve_device(args.device)
    threads = setup_torch_threads(args.threads or None)

    dev_rows = load_split_rows(dev_path)
    test_rows = load_split_rows(test_path)
    dev_pos, dev_neg = split_pos_neg(dev_rows)
    test_pos, test_neg = split_pos_neg(test_rows)
    if not dev_pos or not test_pos:
        raise SystemExit(f"missing positive rows in dev/test ({len(dev_pos)}/{len(test_pos)})")
    external_rows: List[Dict[str, Any]] = []
    if external_path.exists():
        for row in read_jsonl(external_path, skip_invalid=True):
            if isinstance(row.get("query"), str) and row.get("target_kb_id") in kb_by_id:
                external_rows.append(row)

    print(
        f"[eval] KB={len(entries)} dev={len(dev_pos)}+{len(dev_neg)} test={len(test_pos)}+{len(test_neg)} "
        f"external={len(external_rows)} device={device} threads={threads} max_length={args.max_length}"
    )
    kb_sha = sha256_file(kb_path)
    doc_texts = [build_kb_text(entry, max_chars=max_chars) for entry in entries]

    # Global query pool so each model encodes each unique query once.
    all_rows: List[Dict[str, Any]] = dev_rows + test_rows + external_rows
    unique_queries: List[str] = []
    query_to_idx: Dict[str, int] = {}
    for row in all_rows:
        q = (row.get("query") or "").strip()
        if q not in query_to_idx:
            query_to_idx[q] = len(unique_queries)
            unique_queries.append(q)
    row_index: Dict[int, int] = {}
    for row in all_rows:
        row_index[id(row)] = query_to_idx[(row.get("query") or "").strip()]
    for row in dev_neg + test_neg:
        if not row.get("is_negative"):
            row["is_negative"] = True
            if row.get("target_kb_id") is None:
                row.setdefault("negative_type", "unknown")

    def eval_all_rows(scores) -> Dict[str, Any]:
        out: Dict[str, Any] = {
            "dev": evaluate_predictions(
                scores[[row_index[id(r)] for r in dev_rows]], dev_rows, kb_ids, {id(r): i for i, r in enumerate(dev_rows)}
            ),
            "test": evaluate_predictions(
                scores[[row_index[id(r)] for r in test_rows]], test_rows, kb_ids, {id(r): i for i, r in enumerate(test_rows)}
            ),
        }
        if external_rows:
            out["external"] = evaluate_predictions(
                scores[[row_index[id(r)] for r in external_rows]],
                external_rows,
                kb_ids,
                {id(r): i for i, r in enumerate(external_rows)},
            )
        return out

    methods: Dict[str, Dict[str, Any]] = {}
    cache_dir = RESULTS_DIR / "_cache"
    resolved_model, resolved_adapter = resolve_model_paths(args.model, args.adapter, args.base_model)
    use_index_path = None if args.no_index else Path(args.index).expanduser()
    use_index_meta = None if args.no_index else Path(args.index_meta).expanduser()
    model_specs: List[Tuple[str, str, Path, Optional[Path]]] = []
    if args.model or resolved_adapter or resolved_model == Path(args.base_model).expanduser():
        model_specs.append(("finetuned", "微调模型 (LoRA)", resolved_model, resolved_adapter))
    else:
        model_specs.append(("finetuned", f"微调模型 ({resolved_model.name})", resolved_model, resolved_adapter))
    if not args.skip_base:
        model_specs.append(("base", "基座 Qwen3-Embedding-0.6B", Path(args.base_model).expanduser(), None))

    for key, label, model_path, adapter_path in model_specs:
        print(f"[eval] === {key}: {label} ({model_path}" + (f" + {adapter_path}" if adapter_path else "") + ") ===")
        # Only use precomputed index for the finetuned model.
        idx_path = use_index_path if key == "finetuned" else None
        idx_meta = use_index_meta if key == "finetuned" else None
        current_doc_matrix = load_or_encode_docs(
            label=key,
            model_path=model_path,
            adapter_path=adapter_path,
            doc_texts=doc_texts,
            kb_sha=kb_sha,
            device=device,
            max_length=args.max_length,
            max_chars=max_chars,
            threads=threads,
            batch_size=args.batch_size,
            cache_dir=cache_dir,
            use_index_path=idx_path,
            use_index_meta_path=idx_meta,
            index_kb_ids=kb_ids,
        )
        query_matrix = encode_query_matrix(
            label=key,
            model_path=model_path,
            adapter_path=adapter_path,
            queries=unique_queries,
            device=device,
            max_length=args.max_length,
            batch_size=args.batch_size,
            auto_instruction=True,
            cache_dir=cache_dir,
        )
        if query_matrix.shape[1] != current_doc_matrix.shape[1]:
            raise SystemExit(f"dimension mismatch: query {query_matrix.shape} vs doc {current_doc_matrix.shape}")
        scores = query_matrix @ current_doc_matrix.T
        results = eval_all_rows(scores)
        calibration = calibrate_threshold(results["dev"], results["test"])
        methods[key] = {
            "label": label,
            "model_path": str(model_path),
            "adapter_path": str(adapter_path) if adapter_path else None,
            "used_index": bool(idx_path and idx_path.exists()),
            "dev": results["dev"],
            "test": results["test"],
            "external": results.get("external"),
            "calibration": calibration,
        }

    if not args.skip_baselines:
        print("[eval] === keyword baseline ===")
        kw_scores = keyword_score_matrix(unique_queries, entries)
        results = eval_all_rows(kw_scores)
        methods["keyword"] = {
            "label": "关键词基线 (keyword substring)",
            "model_path": None,
            "adapter_path": None,
            "used_index": False,
            "dev": results["dev"],
            "test": results["test"],
            "external": results.get("external"),
            "calibration": calibrate_threshold(results["dev"], results["test"]),
        }
        print("[eval] === tfidf baseline ===")
        tfidf_scores = tfidf_score_matrix(unique_queries, doc_texts)
        results = eval_all_rows(tfidf_scores)
        methods["tfidf"] = {
            "label": "TF-IDF 词法基线",
            "model_path": None,
            "adapter_path": None,
            "used_index": False,
            "dev": results["dev"],
            "test": results["test"],
            "external": results.get("external"),
            "calibration": calibrate_threshold(results["dev"], results["test"]),
        }

    # External eval rollup by target entry split (train/dev/test).
    external_report: Dict[str, Any] = {"present": bool(external_rows)}
    if external_rows:
        external_report["path"] = str(external_path)
        external_report["count"] = len(external_rows)
        external_report["by_split"] = dict(Counter(r.get("split", "unknown") for r in external_rows))
        external_report["by_query_type"] = dict(Counter(r.get("query_type", "unknown") for r in external_rows))
        external_report["methods"] = {}
        for key, m in methods.items():
            ext = m.get("external")
            if not ext:
                continue
            positives = ext["positives"]
            avg = {
                "count": len(positives),
                "top1": round(sum(1 for it in positives if it["rank"] == 1) / len(positives), 4),
                "top3": round(sum(1 for it in positives if it["rank"] and it["rank"] <= 3) / len(positives), 4),
                "mrr": round(sum(1.0 / it["rank"] for it in positives if it["rank"]) / len(positives), 4),
            }
            subsets: Dict[str, Dict[str, Any]] = {}
            by_split: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
            for row, pred in zip(external_rows, positives):
                by_split[row.get("split", "unknown")].append(pred)
            for split, items in by_split.items():
                subsets[split] = {
                    "count": len(items),
                    "top1": round(sum(1 for it in items if it["rank"] == 1) / len(items), 4),
                    "top3": round(sum(1 for it in items if it["rank"] and it["rank"] <= 3) / len(items), 4),
                    "mrr": round(sum(1.0 / it["rank"] for it in items if it["rank"]) / len(items), 4),
                }
            external_report["methods"][key] = {"all": avg, "by_split": subsets}

    # Recommendation: prefer fine-tuned balanced threshold, with fpr5 fallback.
    rec: Dict[str, Any] = {
        "balanced_threshold": None,
        "fpr5_threshold": None,
        "notes": [],
    }
    ft = methods.get("finetuned")
    if ft:
        cal = ft["calibration"]
        rec["balanced_threshold"] = cal["balanced"]["threshold"]
        rec["fpr5_threshold"] = cal["fpr5"]["threshold"]
        test_bal = cal["balanced"].get("test", {})
        rec["notes"].append(
            f"test 上阈值为 {cal['balanced']['threshold']:.3f} 时：正例接受率 {fmt_pct(test_bal.get('positive_acceptance_rate'))}、"
            f"负例拒识率 {fmt_pct(test_bal.get('negative_rejection_rate'))}、OOD 拒识率 {fmt_pct(test_bal.get('ood_rejection_rate'))}、"
            f"返回候选精确率 {fmt_pct(test_bal.get('accepted_top1_precision'))}。"
        )
        rec["notes"].append(
            f"保守阈值 {cal['fpr5']['threshold']:.3f}（dev FPR≤5%）对应的 test 正例接受率 "
            f"{fmt_pct(cal['fpr5'].get('test', {}).get('positive_acceptance_rate'))}、"
            f"负例拒识率 {fmt_pct(cal['fpr5'].get('test', {}).get('negative_rejection_rate'))}。"
        )
        rec["notes"].append("若实际使用时误报代价高，选 fpr5 阈值；若漏检代价高，选 balanced 阈值。")

    # Error analysis for fine-tuned test.
    error_analysis: List[Dict[str, Any]] = []
    if ft:
        for it in ft["test"]["positives"]:
            if it.get("rank") != 1 and it.get("target_score") is not None:
                error_analysis.append(
                    {
                        "query": it["query"],
                        "query_type": it["query_type"],
                        "target_kb_id": it["target_kb_id"],
                        "top1_kb_id": it["top1_kb_id"],
                        "target_score": round(it["target_score"], 4),
                        "top1_score": round(it["top1_score"], 4),
                        "rank": it["rank"],
                    }
                )
        error_analysis.sort(key=lambda x: (-(x["top1_score"] - x["target_score"]), x["target_kb_id"]))
        error_analysis = error_analysis[: args.error_limit]

    # Strip bulky per-row lists from JSON except compact predictions? Keep compact
    # positive/negative metrics for reproducibility, drop raw top1_score_values.
    def slim_method(m: Dict[str, Any]) -> Dict[str, Any]:
        slim = dict(m)
        for split_name in ("dev", "test", "external"):
            split = slim.get(split_name)
            if not split:
                continue
            slim[split_name] = {
                "positive": split["positive"],
                "negative": {
                    "count": split["negative"]["count"],
                    "by_type": split["negative"]["by_type"],
                    "top1_score_mean": round(
                        sum(split["negative"]["top1_score_values"]) / len(split["negative"]["top1_score_values"]), 4
                    )
                    if split["negative"]["top1_score_values"]
                    else None,
                },
                "per_query_type": split.get("per_query_type", {}),
            }
        return slim

    report = {
        "metadata": {
            "created_at": utc_now_iso(),
            "kb_path": str(kb_path),
            "kb_sha256": kb_sha,
            "kb_entries": len(entries),
            "model_id": args.model_name,
            "base_model_id": BASE_MODEL_ID,
            "base_model": str(Path(args.base_model).resolve()),
            "finetuned_model_path": str(resolved_model),
            "finetuned_adapter_path": str(resolved_adapter) if resolved_adapter else None,
            "query_instruction": QUERY_INSTRUCTION,
            "max_length": args.max_length,
            "doc_text_max_chars": max_chars,
            "index_path": str(Path(args.index).expanduser()) if not args.no_index else None,
            "train_file": str(data_dir / "fp_train.jsonl"),
            "dev_file": str(dev_path),
            "test_file": str(test_path),
            "external_file": str(external_path) if external_rows else None,
            "elapsed_seconds": round(time.time() - t_start, 1),
            "device": device,
            "threads": threads,
        },
        "dataset": {
            "dev": {
                "positive": len(dev_pos),
                "negative": len(dev_neg),
                "ood": sum(1 for r in dev_neg if r.get("negative_type") == "ood"),
                "ambiguous": sum(1 for r in dev_neg if r.get("negative_type") != "ood"),
                "query_types": dict(Counter(r.get("query_type", "unknown") for r in dev_pos)),
            },
            "test": {
                "positive": len(test_pos),
                "negative": len(test_neg),
                "ood": sum(1 for r in test_neg if r.get("negative_type") == "ood"),
                "ambiguous": sum(1 for r in test_neg if r.get("negative_type") != "ood"),
                "query_types": dict(Counter(r.get("query_type", "unknown") for r in test_pos)),
            },
            "external": {
                "present": bool(external_rows),
                "positive": len(external_rows),
                "negative": 0,
                "by_target_split": dict(Counter(r.get("split", "unknown") for r in external_rows)),
            },
        },
        "methods": {key: slim_method(m) for key, m in methods.items()},
        "external_eval": external_report,
        "recommendation": rec,
        "error_analysis": error_analysis,
        "calibration_grid_note": "thresholds are 4-decimal midpoints of observed dev top1 scores",
    }
    out_json = Path(args.out_json).expanduser()
    out_md = Path(args.out_md).expanduser()
    write_json(out_json, report)
    md = build_markdown(report)
    out_md.parent.mkdir(parents=True, exist_ok=True)
    out_md.write_text(md, encoding="utf-8")

    # Console summary
    print("\n[eval] === summary (test) ===")
    for key in ("finetuned", "base", "keyword", "tfidf"):
        if key not in methods:
            continue
        p = methods[key]["test"]["positive"]
        print(
            f"  {key:10s} top1={fmt_pct(p.get('top1'))} top3={fmt_pct(p.get('top3'))} mrr={fmt_num(p.get('mrr'))} "
            f"pos_score={fmt_num(p.get('mean_top1_score'))}"
        )
    if rec["balanced_threshold"] is not None:
        print(
            f"[eval] recommended min_score: balanced={rec['balanced_threshold']} fpr5={rec['fpr5_threshold']}"
        )
    print(f"[eval] wrote {out_json}")
    print(f"[eval] wrote {out_md} (elapsed {time.time() - t_start:.1f}s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
