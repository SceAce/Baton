#!/usr/bin/env python3
"""Merge a trained LoRA adapter into the base model and export a standalone model.

The exported model directory can be loaded with plain transformers (served by
serve_embeddings.py and used by build_index.py). Weights are saved as bf16 by
default (~1.2 GB) to keep disk usage low; the runtime loads them in float32 on
CPU for speed.
"""
from __future__ import annotations

import argparse
import shutil
import sys
import time
from pathlib import Path
from typing import Optional, Sequence

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import (  # noqa: E402
    ADAPTER_DIR,
    BASE_MODEL_DIR,
    MERGED_MODEL_DIR,
    MODEL_ID,
    utc_now_iso,
    write_json,
)


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-model", default=str(BASE_MODEL_DIR))
    parser.add_argument("--adapter", default=str(ADAPTER_DIR))
    parser.add_argument("--output-dir", default=str(MERGED_MODEL_DIR))
    parser.add_argument("--dtype", choices=["bfloat16", "float32"], default="bfloat16")
    args = parser.parse_args(argv)

    import torch
    from transformers import AutoModel, AutoTokenizer
    from peft import PeftModel

    base = Path(args.base_model).expanduser()
    adapter = Path(args.adapter).expanduser()
    out_dir = Path(args.output_dir).expanduser()
    if not (adapter / "adapter_config.json").exists():
        raise SystemExit(f"adapter not found: {adapter}")

    t0 = time.time()
    print(f"[merge] base={base}")
    print(f"[merge] adapter={adapter}")
    tokenizer = AutoTokenizer.from_pretrained(str(base), trust_remote_code=False)
    tokenizer.padding_side = "right"
    # Load and merge in float32 for numerical safety, then optionally cast.
    base_model = AutoModel.from_pretrained(str(base), dtype=torch.float32, trust_remote_code=False)
    peft_model = PeftModel.from_pretrained(base_model, str(adapter), is_trainable=False)
    merged = peft_model.merge_and_unload()
    merged.eval()
    if args.dtype == "bfloat16":
        merged = merged.to(torch.bfloat16)
        weight_dtype = "bfloat16"
    else:
        merged = merged.to(torch.float32)
        weight_dtype = "float32"

    out_dir.mkdir(parents=True, exist_ok=True)
    try:
        merged.save_pretrained(str(out_dir), safe_serialization=True)
    except TypeError:
        merged.save_pretrained(str(out_dir))
    tokenizer.save_pretrained(str(out_dir))
    # Keep provenance next to the exported weights.
    for extra in ("training_config.json",):
        src = adapter / extra
        if src.exists():
            shutil.copy2(src, out_dir / extra)
    meta = {
        "created_at": utc_now_iso(),
        "model_id": MODEL_ID,
        "base_model": str(base.resolve()),
        "base_model_id": "Qwen/Qwen3-Embedding-0.6B",
        "adapter": str(adapter.resolve()),
        "output_dir": str(out_dir.resolve()),
        "weights_dtype": weight_dtype,
        "pooling": "last_token",
        "license": "Apache-2.0 (base), adapter trained locally from KB; see README",
        "elapsed_seconds": round(time.time() - t0, 1),
    }
    write_json(out_dir / "merge_meta.json", meta)
    print(f"[merge] wrote merged model ({weight_dtype}) -> {out_dir} in {time.time() - t0:.1f}s")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
