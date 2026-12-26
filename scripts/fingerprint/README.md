# 指纹小模型工具链（Qwen3-Embedding-0.6B + CTF 知识库）

本目录负责 Baton 指纹识别小模型的离线数据、LoRA 对比微调、评测、预计算索引与本地推理服务。

## 设计概览

- **基座**：`Qwen/Qwen3-Embedding-0.6B`（Apache-2.0，1024 维，多语言；模型缓存于仓库外/`models/fingerprint/base/`，已加入 `.gitignore`）。
- **训练数据**：由 `prepare_dataset.py` 从 `data/knowledge/ctf_kb.jsonl` 自动生成多样化的“材料指纹 → 目标知识条目”查询（模拟文件名、类型、魔数、关键字符串、错拼、中英混合、短线索等），按目标条目标注 train/dev/test 防泄漏，并带 hard negatives 与 OOD/无匹配负例。
- **训练**：`train_embedding.py` 使用 PEFT LoRA（r=8）做对比学习，损失为 InfoNCE（MultipleNegativesRankingLoss 变体，含每个查询的 hard negatives）；默认 CPU 可跑的配置，支持 CUDA 设备。
- **评测**：`evaluate.py` 在同一 KB/查询切分上比较微调模型、基座模型、关键词基线与 TF-IDF 基线，报告 Top-1/Top-3/Top-5、MRR、阈值拒识（dev 校准、test 度量）及外部 `eval_queries.jsonl` 结果。
- **索引与服务**：`build_index.py` 用合并后的模型编码知识库，生成 Rust `local_model` 指纹后端使用的 `data/knowledge/embeddings.jsonl`（每行 `{"kb_id","model","dim","vector"}`）和 `embeddings.meta.json`；`serve_embeddings.py` 在 `127.0.0.1:8090` 提供本地 OpenAI 兼容 `/v1/embeddings` 服务。
- **模型 ID**：`baton-ctf-qwen3-embedding-0.6b`；索引中记录该 ID，Rust 配置 `models.<embedding>.model` 必须一致。
- **隐私边界**：训练/评测/索引只使用公开 CTF 知识库与合成查询；本地推理服务只监听 loopback，不记录请求正文，不包含密钥。

## 环境

训练环境位于仓库外（示例：`/home/sceace/Tools/Model/fp-venv`，Python 3.12，CPU 版 PyTorch 2.16 + transformers + peft + accelerate；约 1.1 GB）。重新创建时：

```sh
uv venv --python 3.12 /path/to/fp-venv
/path/to/fp-venv/bin/pip install --no-cache-dir torch --index-url https://download.pytorch.org/whl/cpu
/path/to/fp-venv/bin/pip install --no-cache-dir transformers peft accelerate numpy
```

磁盘空间有限时注意清理 pip/HF 缓存；模型与训练产物均放在 `models/fingerprint/`（已忽略，不提交大文件）。

## 完整流程

```sh
PY=/path/to/fp-venv/bin/python

# 1) 生成合成训练/评测数据（读取 data/knowledge/ctf_kb.jsonl 与可选 eval_queries.jsonl）
$PY scripts/fingerprint/prepare_dataset.py
# 产物：data/knowledge/fp_train.jsonl、fp_dev.jsonl、fp_test.jsonl、fp_dataset_meta.json

# 2) LoRA 对比微调（CPU 示例；有小显存 GPU 时可 --device cuda）
$PY scripts/fingerprint/train_embedding.py --device cpu --threads 10 --max-steps 80 --batch-size 4 --epochs 3
# 产物：models/fingerprint/qwen3-embedding-0.6b-ctf-lora/（adapter）
#       scripts/fingerprint/results/train_log_*.jsonl、train_config_*.json

# 3) 合并 LoRA adapter 到独立模型目录（推理/发布更方便）
$PY scripts/fingerprint/merge_lora.py

# 4) 生成预计算向量索引（Rust local_model 使用）
$PY scripts/fingerprint/build_index.py --device cpu
# 产物：data/knowledge/embeddings.jsonl、embeddings.meta.json

# 4b) 只新增/修改了卡片元数据或新增卡片时，增量更新已有索引（推荐）
$PY scripts/fingerprint/build_index.py --device cpu --reuse-index
# - 仅当旧 meta 的 doc_text_version / max_length / doc_text_max_chars / index_sha256
#   全部匹配、且 entry_doc_hashes 未变时复用旧向量；只编码新增/变更的条目。
# - 只改 KB 元数据（如 v2 字段、kb_stats）时 0 条编码、秒级完成。
# - 改变 build_kb_text / max_length / max_chars 时必须显式全量重建，不要把 --reuse-index 当默认。

# 5) 评测（与基座/关键词/TF-IDF 对比；包含外部 eval_queries）
$PY scripts/fingerprint/evaluate.py --device cpu --external-file data/knowledge/eval_queries.jsonl
# 产物：scripts/fingerprint/results/eval_metrics.json、eval_report.md

# 6) 启动本地 OpenAI 兼容 embedding 服务（Rust 指纹 local_model 模式使用）
$PY scripts/fingerprint/serve_embeddings.py --host 127.0.0.1 --port 8090
# GET /health, GET /v1/models, POST /v1/embeddings
```

## 与 Baton Rust 配置对接

在 `~/.config/baton/config.toml`（或 WebUI“模型与配置”）中：

```toml
[providers.local-embed]
kind = "openai_compatible"
base_url = "http://127.0.0.1:8090/v1"
timeout_secs = 60

[models.qwen-embed]
provider = "local-embed"
model = "baton-ctf-qwen3-embedding-0.6b"
timeout_secs = 60

[roles]
embedding = "qwen-embed"

[fingerprint]
mode = "local_model"
kb_path = "data/knowledge/ctf_kb.jsonl"
index_path = "data/knowledge/embeddings.jsonl"
min_score = 0.35
max_candidates = 3
timeout_secs = 30
```

`local_model` 模式只把查询文本发送到本地嵌入端点，知识库条目向量从 `embeddings.jsonl` 在本地计算余弦相似度；不会把附件原文发到外部服务。未命中返回 `NoMatch`，模型/索引缺失或格式错报 `Error`，超时报 `Timeout`，不会静默回退关键词匹配。

## 当前结果（2026-12-20）

- 基座：`Qwen/Qwen3-Embedding-0.6B`（Apache-2.0），LoRA r=8，80 optimizer steps，训练 80 步约 2109 s（CPU 10 线程），最终 step loss 0.5906 / acc 0.75。
- 训练数据：6156 条 train 查询 / 358 个目标条目；dev 1326 + 28 负例，test 1324 + 28 负例；按目标条目切分，test 目标在训练中不可见。
- 合并模型：`models/fingerprint/qwen3-embedding-0.6b-ctf`；索引：`data/knowledge/embeddings.jsonl`（**当前 2257 条 × 1024 维**；1957 条基线建于 2026-12-24，2026-12-25 增量追加 112 张 tech/gadget 卡后为 2069 条，2026-12-26 迁移 schema v2 + 7 张 trap + 28 张 WP + 19 张 P0/playbook 后为 2124 条；下表为 2026-12-20 原始 512 条基线评测）。
- 测试集（test，1324 正例 + 28 负例）：

| 方法 | Top-1 | Top-3 | MRR | 正例 top1 分数均值 |
| --- | ---: | ---: | ---: | ---: |
| 微调模型 `baton-ctf-qwen3-embedding-0.6b` | **55.6%** | **70.5%** | **0.6425** | 0.4815 |
| 基座 Qwen3-Embedding-0.6B | 36.3% | 49.3% | 0.4512 | 0.6439 |
| 关键词基线 | 68.5% | 79.0% | 0.7563 | 0.6592 |
| TF-IDF 基线 | 54.1% | 66.8% | 0.6266 | 0.1839 |

- 相对基座：Top-1 +19.3 个百分点，Top-3 +21.1，MRR +0.1913。
- 外部 `eval_queries.jsonl`（160 条，本地 Qwen4 合成）：微调模型 Top-1 90.6% / Top-3 98.1% / MRR 0.9468，高于基座（81.2% / 91.9% / 0.8730）与关键词基线（69.4% / 81.9% / 0.7723）。
- 阈值：2026-12-24 在 1957 条基线 KB 上重新验证（2026-12-26 由 2124 追加 133 张 WP + 1 张 ret2text 到 2257 后沿用该阈值），`local_model`/`embedding` 推荐 `min_score=0.35`（old_eval/desc/CVE 正例接受率 100%/96.8%/100%；真实 OOD 放行 6.7%，而 `0.298` 时 OOD 放行 46.7%）。历史 dev 校准值 `0.298`（balanced）/`0.3865`（FPR≤5%）仍可在旧 `eval_report.md` / `eval_metrics.json` 查阅。CVE/CWE/GHSA 精确编号由 identifier 通道优先返回。
- 说明：合成 `weak_short`/`filename_only`/`magic_clue` 查询对纯语义嵌入仍困难；关键词基线在包含显式关键词的合成查询上较强。真实题目接入后建议用实际指纹日志复核阈值与命中质量。
- 2026-12-24 质量轮次（基线 1957 条）：CVE 标题/版本/子组件去重 + CVE AWG/NVD `affected` 回填（114→1）；CVE 查询 Top-1 为 2020–2023 **90.6%**、2024–2026 **83.5%**，年份正确率 96.1%/93.4%；真实题面 31 条 Top-1 **96.8%**、Top-3 100%；CVE/CWE/GHSA 精确编号由 `identifier` 通道精确置顶；强网杯 2026 重复 WP 合并 118→38；OpenHarmony/NCO/energyCTF 回填 30 条；详见 `Baton-KnowledgeBase-Quality-Evolution-Audit.md`。
- 训练/评测产物位于本地 `models/fingerprint/` 与 `scripts/fingerprint/results/`；`data/knowledge/fp_*.jsonl` 由 KB 生成，已在 `.gitignore` 中忽略，可按上述命令复现。知识库来源与许可证见 `data/knowledge/README.md` 与 `docs/KNOWLEDGE_BASE.md`。
