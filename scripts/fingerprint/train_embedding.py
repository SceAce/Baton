#!/usr/bin/env python3
"""Contrastive LoRA fine-tuning for the Qwen3-Embedding-0.6B CTF fingerprint model.

Loss: MultipleNegativesRankingLoss (InfoNCE over in-batch positives as negatives)
plus each query's own hard negatives. Positives are KB document texts built by
``common.build_kb_text``; queries use the Qwen3-Embedding instruction prefix.
Batches always contain distinct target kb_ids so no row has duplicate positives.

Designed to work on CPU (6-12 threads) as well as a small CUDA GPU. Defaults are
a CPU-friendly configuration (batch 4, 1 hard negative, last-token pooling,
float32) with a fixed random seed; see README for timings and trade-offs.

Outputs:
  <adapter-out>/adapter_config.json, adapter_model.safetensors, training_config.json
  <log-dir>/train_log.jsonl    per-step loss/accuracy/lr/timing
  <log-dir>/train_config.json  full run metadata
"""
from __future__ import annotations

import argparse
import json
import math
import os
import platform
import random
import resource
import sys
import time
from collections import defaultdict
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    ADAPTER_DIR,
    BASE_MODEL_DIR,
    MODEL_ID,
    QUERY_INSTRUCTION,
    RESULTS_DIR,
    build_kb_text,
    format_query_text,
    last_token_pool,
    load_embedding_model,
    load_kb_entries,
    read_jsonl,
    resolve_kb_path,
    setup_torch_threads,
    sha256_file,
    utc_now_iso,
    write_json,
    write_jsonl,
)


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base-model", default=str(BASE_MODEL_DIR))
    parser.add_argument("--kb", default=None)
    parser.add_argument("--train-file", default=None, help="default <data-dir>/fp_train.jsonl")
    parser.add_argument("--data-dir", default=None, help="default data/knowledge")
    parser.add_argument("--adapter-out", default=str(ADAPTER_DIR))
    parser.add_argument("--log-dir", default=str(RESULTS_DIR))
    parser.add_argument("--run-name", default="lora")
    parser.add_argument("--epochs", type=int, default=3)
    parser.add_argument("--max-steps", type=int, default=80, help="optimizer steps cap (0 = epochs-driven)")
    parser.add_argument("--batch-size", type=int, default=4, help="queries per microbatch (distinct kb_ids)")
    parser.add_argument("--grad-accum", type=int, default=1)
    parser.add_argument("--lr", type=float, default=2e-4)
    parser.add_argument("--weight-decay", type=float, default=0.01)
    parser.add_argument("--warmup-ratio", type=float, default=0.1)
    parser.add_argument("--lora-r", type=int, default=8)
    parser.add_argument("--lora-alpha", type=int, default=16)
    parser.add_argument("--lora-dropout", type=float, default=0.05)
    parser.add_argument(
        "--lora-target-modules",
        default="q_proj,k_proj,v_proj,o_proj,gate_proj,up_proj,down_proj",
        help="comma-separated module names",
    )
    parser.add_argument("--temperature", type=float, default=0.05, help="InfoNCE temperature")
    parser.add_argument("--max-query-length", type=int, default=128)
    parser.add_argument("--max-doc-length", type=int, default=320)
    parser.add_argument("--hard-negatives", type=int, default=1, help="max hard negatives per query (0-3)")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--device", choices=["auto", "cpu", "cuda"], default="auto")
    parser.add_argument("--dtype", choices=["float32", "bfloat16"], default="float32")
    parser.add_argument("--threads", type=int, default=0, help="torch CPU threads (0 = torch default)")
    parser.add_argument("--grad-checkpointing", action="store_true", help="lower memory, ~30%% slower on CPU")
    parser.add_argument("--log-every", type=int, default=1)
    parser.add_argument("--save-every", type=int, default=0, help="checkpoint adapter every N optimizer steps (0=end only)")
    parser.add_argument("--max-train-rows", type=int, default=0, help="subsample train rows (0 = all)")
    args = parser.parse_args(argv)
    return args


def resolve_device(requested: str):
    import torch

    if requested == "cpu":
        return torch.device("cpu")
    if requested == "cuda":
        if not torch.cuda.is_available():
            raise SystemExit("CUDA requested but torch.cuda.is_available() is false (CPU-only torch?)")
        return torch.device("cuda")
    return torch.device("cuda" if torch.cuda.is_available() else "cpu")


class GroupedBatchSampler:
    """Sample microbatches with distinct target kb_ids.

    Every epoch shuffles kb_id groups and rows within each group, then draws one
    row per group per batch. This guarantees the in-batch positive columns are
    distinct documents (no duplicate-positive false negatives).
    """

    def __init__(self, rows: List[Dict[str, Any]], batch_size: int, seed: int):
        self.batch_size = max(1, batch_size)
        self.seed = seed
        self.groups: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
        for row in rows:
            self.groups[row["target_kb_id"]].append(row)
        self.group_ids = sorted(self.groups)
        self.epoch = 0

    def __len__(self) -> int:
        # expected batches per epoch (upper bound; groups may be exhausted unevenly)
        total = sum(len(v) for v in self.groups.values())
        return max(1, math.ceil(total / self.batch_size))

    def iter_epoch(self, epoch: int):
        rng = random.Random(self.seed + epoch * 7919)
        group_order = self.group_ids[:]
        rng.shuffle(group_order)
        queues: Dict[str, List[Dict[str, Any]]] = {}
        for gid in group_order:
            rows = self.groups[gid][:]
            rng.shuffle(rows)
            queues[gid] = rows
        active = [gid for gid in group_order if queues[gid]]
        batch_idx = 0
        while active:
            # Prefer groups that still have rows, keeping groups distinct per batch.
            chosen = active[: self.batch_size]
            batch: List[Dict[str, Any]] = []
            for gid in chosen:
                batch.append(queues[gid].pop())
            # Drop exhausted groups but rotate the order so remaining groups are
            # paired with different partners in the next batch.
            active = [gid for gid in active if queues[gid]]
            if active and len(active) > 1:
                # Rotate by one so subsets mix across batches.
                active = active[1:] + active[:1]
            if len(batch) >= 2 or any(r.get("hard_negative_ids") for r in batch):
                yield batch_idx, batch
                batch_idx += 1


def build_hn_index(
    batch: List[Dict[str, Any]], kb_texts: Dict[str, str], max_hard_negatives: int
) -> Tuple[List[str], List[str], List[List[int]]]:
    """Return (target_ids, doc_texts, hard_negative_doc_indices_per_row).

    doc_texts[0..B-1] are the positive documents; rows' hard negatives follow,
    de-duplicated per batch. Hard negatives that match any target in the batch
    are skipped to avoid duplicate-positive/false-negative columns.
    """
    batch_targets = {row["target_kb_id"] for row in batch}
    target_ids = [row["target_kb_id"] for row in batch]
    docs: List[str] = [kb_texts[tid] for tid in target_ids]
    index_by_text: Dict[str, int] = {text: idx for idx, text in enumerate(docs)}
    hn_indices: List[List[int]] = []
    for row in batch:
        row_hn: List[int] = []
        if max_hard_negatives <= 0:
            hn_indices.append(row_hn)
            continue
        for neg_id in row.get("hard_negative_ids", []) or []:
            if len(row_hn) >= max_hard_negatives:
                break
            if neg_id == row["target_kb_id"] or neg_id in batch_targets:
                continue
            if neg_id not in kb_texts:
                continue
            text = kb_texts[neg_id]
            if text in index_by_text:
                idx = index_by_text[text]
            else:
                idx = len(docs)
                docs.append(text)
                index_by_text[text] = idx
            if idx not in row_hn:
                row_hn.append(idx)
        hn_indices.append(row_hn)
    return target_ids, docs, hn_indices


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    import torch
    import torch.nn.functional as F
    from peft import LoraConfig, TaskType, get_peft_model

    t_start = time.time()
    torch.manual_seed(args.seed)
    random.seed(args.seed)
    threads = setup_torch_threads(args.threads or None)
    device = resolve_device(args.device)

    kb_path = resolve_kb_path(args.kb)
    data_dir = Path(args.data_dir).expanduser() if args.data_dir else kb_path.parent
    train_path = Path(args.train_file).expanduser() if args.train_file else data_dir / "fp_train.jsonl"
    if not train_path.exists():
        raise SystemExit(f"train file not found: {train_path} (run prepare_dataset.py first)")
    kb_entries = load_kb_entries(kb_path)
    kb_by_id = {entry["id"]: entry for entry in kb_entries}
    kb_texts = {entry["id"]: build_kb_text(entry) for entry in kb_entries}

    rows = read_jsonl(train_path)
    clean_rows: List[Dict[str, Any]] = []
    for row in rows:
        query = row.get("query")
        target = row.get("target_kb_id")
        if not isinstance(query, str) or not query.strip() or target not in kb_by_id:
            continue
        clean_rows.append(row)
    if args.max_train_rows > 0 and len(clean_rows) > args.max_train_rows:
        rng_sub = random.Random(args.seed)
        rng_sub.shuffle(clean_rows)
        clean_rows = clean_rows[: args.max_train_rows]
    if not clean_rows:
        raise SystemExit(f"no usable training rows in {train_path}")
    print(
        f"[train] rows={len(clean_rows)} targets={len({r['target_kb_id'] for r in clean_rows})} "
        f"kb={len(kb_entries)} device={device} threads={threads} dtype={args.dtype}"
    )

    # ---- model + LoRA -----------------------------------------------------
    print(f"[train] loading base model {args.base_model}")
    tokenizer, base_model = load_embedding_model(
        Path(args.base_model),
        adapter_path=None,
        device=str(device),
        dtype=args.dtype,
    )
    base_model.train()
    target_modules = [m.strip() for m in args.lora_target_modules.split(",") if m.strip()]
    lora_config = LoraConfig(
        r=args.lora_r,
        lora_alpha=args.lora_alpha,
        lora_dropout=args.lora_dropout,
        bias="none",
        target_modules=target_modules,
        task_type=TaskType.FEATURE_EXTRACTION,
    )
    model = get_peft_model(base_model, lora_config)
    if args.grad_checkpointing:
        model.gradient_checkpointing_enable(gradient_checkpointing_kwargs={"use_reentrant": False})
        model.enable_input_require_grads()
    trainable = [p for p in model.parameters() if p.requires_grad]
    trainable_params = sum(p.numel() for p in trainable)
    total_params = sum(p.numel() for p in model.parameters())
    print(f"[train] LoRA params={trainable_params:,} ({100.0 * trainable_params / total_params:.2f}% of {total_params:,})")

    optimizer = torch.optim.AdamW(trainable, lr=args.lr, weight_decay=args.weight_decay)

    sampler = GroupedBatchSampler(clean_rows, args.batch_size, args.seed)
    batches_per_epoch = len(sampler)
    total_micro_batches = batches_per_epoch * args.epochs
    total_opt_steps = max(1, total_micro_batches // max(1, args.grad_accum))
    if args.max_steps > 0:
        total_opt_steps = min(total_opt_steps, args.max_steps)
    warmup_steps = int(total_opt_steps * args.warmup_ratio)

    def lr_lambda(step: int) -> float:
        if warmup_steps > 0 and step < warmup_steps:
            return (step + 1) / warmup_steps
        progress = (step - warmup_steps) / max(1, total_opt_steps - warmup_steps)
        progress = min(1.0, max(0.0, progress))
        return 0.05 + 0.95 * 0.5 * (1.0 + math.cos(math.pi * progress))

    scheduler = torch.optim.lr_scheduler.LambdaLR(optimizer, lr_lambda)

    log_dir = Path(args.log_dir).expanduser()
    log_dir.mkdir(parents=True, exist_ok=True)
    log_path = log_dir / f"train_log_{args.run_name}.jsonl"
    adapter_out = Path(args.adapter_out).expanduser()
    adapter_out.mkdir(parents=True, exist_ok=True)

    def encode_batch(texts: Sequence[str], max_length: int):
        encoded = tokenizer(
            list(texts),
            padding=True,
            truncation=True,
            max_length=max_length,
            return_tensors="pt",
        )
        encoded = {key: value.to(device) for key, value in encoded.items()}
        output = model(**encoded)
        hidden = output.last_hidden_state if hasattr(output, "last_hidden_state") else output[0]
        pooled = last_token_pool(hidden, encoded["attention_mask"])
        normalized = F.normalize(pooled.float(), p=2, dim=-1)
        return normalized, int(encoded["attention_mask"].sum().item())

    log_rows: List[Dict[str, Any]] = []
    opt_step = 0
    micro_count = 0
    stop = False
    epoch_train_seconds = 0.0
    last_loss = float("nan")
    last_acc = float("nan")

    print(
        f"[train] steps: batches/epoch={batches_per_epoch} micro={total_micro_batches} "
        f"opt_total={total_opt_steps} warmup={warmup_steps} lr={args.lr} temp={args.temperature}"
    )

    model.train()
    for epoch in range(args.epochs):
        if stop:
            break
        epoch_started = time.time()
        micro_in_epoch = 0
        for batch_idx, batch in sampler.iter_epoch(epoch):
            if opt_step >= total_opt_steps:
                stop = True
                break
            step_started = time.time()
            target_ids, docs, hn_indices = build_hn_index(batch, kb_texts, args.hard_negatives)
            queries = [format_query_text(row["query"], apply_instruction=True) for row in batch]
            q_emb, qtok = encode_batch(queries, args.max_query_length)
            d_emb, dtok = encode_batch(docs, args.max_doc_length)
            bsz = len(batch)
            # Every positive and every hard-negative document in the batch is a
            # candidate for every query. Positives occupy columns 0..B-1; hard
            # negatives were filtered so none shares a target with the batch.
            logits = (q_emb @ d_emb.T) / args.temperature  # [B, B + H]
            labels = torch.arange(bsz, device=device)
            loss = F.cross_entropy(logits, labels)
            scaled_loss = loss / max(1, args.grad_accum)
            scaled_loss.backward()

            micro_count += 1
            micro_in_epoch += 1
            did_step = micro_count % max(1, args.grad_accum) == 0
            if did_step:
                torch.nn.utils.clip_grad_norm_(trainable, 1.0)
                optimizer.step()
                optimizer.zero_grad(set_to_none=True)
                scheduler.step()
                opt_step += 1
                if args.save_every > 0 and opt_step % args.save_every == 0 and opt_step < total_opt_steps:
                    model.save_pretrained(str(adapter_out))
                    print(f"[train] checkpoint saved at step {opt_step} -> {adapter_out}")
            with torch.no_grad():
                preds = logits.argmax(dim=1)
                acc = (preds == labels).float().mean().item()
            last_loss = float(loss.item())
            last_acc = float(acc)
            elapsed = time.time() - epoch_started
            if opt_step > 0 and opt_step % max(1, args.log_every) == 0 and did_step:
                log_row = {
                    "step": opt_step,
                    "epoch": epoch,
                    "micro": micro_count,
                    "batch_size": bsz,
                    "candidates": int(logits.shape[1]),
                    "loss": round(last_loss, 5),
                    "acc": round(last_acc, 4),
                    "lr": scheduler.get_last_lr()[0] if did_step else optimizer.param_groups[0]["lr"],
                    "step_seconds": round(time.time() - step_started, 3),
                    "query_tokens": qtok,
                    "doc_tokens": dtok,
                    "elapsed_s": round(time.time() - t_start, 1),
                    "rss_mb": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss // 1024,
                }
                log_rows.append(log_row)
                print(
                    f"[train] step {opt_step}/{total_opt_steps} ep={epoch} loss={last_loss:.4f} "
                    f"acc={last_acc:.2f} lr={log_row['lr']:.2e} {log_row['step_seconds']:.2f}s "
                    f"tok(q={qtok},d={dtok}) rss={log_row['rss_mb']}MB"
                )
            if stop or opt_step >= total_opt_steps:
                stop = True
                break
        epoch_train_seconds += time.time() - epoch_started
        print(f"[train] epoch {epoch} done in {time.time() - epoch_started:.1f}s (opt_steps={opt_step})")

    # Flush any pending accumulated gradients at the end.
    if micro_count % max(1, args.grad_accum) != 0 and opt_step < total_opt_steps:
        torch.nn.utils.clip_grad_norm_(trainable, 1.0)
        optimizer.step()
        optimizer.zero_grad(set_to_none=True)
        opt_step += 1

    model.eval()
    print(f"[train] saving adapter to {adapter_out}")
    model.save_pretrained(str(adapter_out))
    write_jsonl(log_path, log_rows)

    import torch as _torch
    import transformers as _transformers
    import peft as _peft

    total_seconds = time.time() - t_start
    config_record = {
        "run_name": args.run_name,
        "created_at": utc_now_iso(),
        "model_id": MODEL_ID,
        "method": "LoRA contrastive fine-tuning (MultipleNegativesRankingLoss + hard negatives)",
        "base_model": str(Path(args.base_model).resolve()),
        "base_model_id": "Qwen/Qwen3-Embedding-0.6B",
        "base_model_license": "Apache-2.0",
        "pooling": "last_token",
        "query_instruction": QUERY_INSTRUCTION,
        "query_instruction_note": "queries are prefixed with QUERY_INSTRUCTION; documents/KB entries are raw",
        "kb_path": str(kb_path),
        "kb_sha256": sha256_file(kb_path),
        "kb_entry_count": len(kb_entries),
        "train_file": str(train_path.resolve()),
        "train_file_sha256": sha256_file(train_path),
        "train_rows": len(clean_rows),
        "train_targets": len({r["target_kb_id"] for r in clean_rows}),
        "adapter_dir": str(adapter_out.resolve()),
        "results_log": str(log_path.resolve()),
        "hyperparameters": {
            "epochs": args.epochs,
            "max_steps": args.max_steps,
            "batch_size": args.batch_size,
            "grad_accum": args.grad_accum,
            "lr": args.lr,
            "weight_decay": args.weight_decay,
            "warmup_ratio": args.warmup_ratio,
            "temperature": args.temperature,
            "max_query_length": args.max_query_length,
            "max_doc_length": args.max_doc_length,
            "hard_negatives": args.hard_negatives,
            "seed": args.seed,
            "dtype": args.dtype,
            "grad_checkpointing": args.grad_checkpointing,
            "threads": threads,
        },
        "lora": {
            "r": args.lora_r,
            "alpha": args.lora_alpha,
            "dropout": args.lora_dropout,
            "target_modules": target_modules,
            "trainable_params": trainable_params,
            "total_params": total_params,
        },
        "train_steps_completed": opt_step,
        "micro_batches_completed": micro_count,
        "planned_opt_steps": total_opt_steps,
        "last_loss": last_loss,
        "last_train_accuracy": last_acc,
        "elapsed_seconds": round(total_seconds, 1),
        "epoch_train_seconds": round(epoch_train_seconds, 1),
        "environment": {
            "python": sys.version.split()[0],
            "platform": platform.platform(),
            "torch": _torch.__version__,
            "transformers": _transformers.__version__,
            "peft": _peft.__version__,
            "cuda_available": bool(_torch.cuda.is_available()),
            "device": str(device),
            "cpu_threads": threads,
        },
    }
    write_json(adapter_out / "training_config.json", config_record)
    write_json(log_dir / f"train_config_{args.run_name}.json", config_record)
    if args.run_name == "lora":
        write_json(log_dir / "train_config.json", config_record)
    print(
        f"[train] done: opt_steps={opt_step} elapsed={total_seconds:.1f}s "
        f"last_loss={last_loss:.4f} last_acc={last_acc:.2f}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
