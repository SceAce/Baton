# P2 评估：schema v2 字段与 `build_kb_text` / `max_length` 的匹配度

日期：2026-12-26｜脚本：`scripts/knowledge/p2_doc_text_analysis.py`｜只读分析，未改索引/KB。

- KB：`/home/sceace/ProJect/Baton/data/knowledge/ctf_kb.jsonl`，**2257** 条，sha256 `e6ab561678ebada515be2bfab5c7f2055c6545efba13fd4bc0767387520d56e8`
- 当前约定：`doc_text_version=kbtext-v1`，`max_chars=800`，`max_length=320`；文档文本字段为 title/summary/keywords/fingerprints/excerpt/category/commands，**不含** v2 的 when/steps/verify/pitfalls/negative_result_checks/trap_tags。
- 已填充 v2 pitfalls/negative 的卡：**623** 条（占 27.6%）。

## 1. 现状（v1 文本，320 tokens / 800 字符）

| 指标 | 值 |
| --- | ---: |
| 文档字符数 ≥ 800（被 800 字符截断） | **657 / 2257**（29.1%） |
| 文档 token 数 > 320（被 320 截断） | **679 / 2257**（30.1%） |
| 全体文档 token 中位数 / p90 / 最大 | 262 / 441 / 604 |

结论：即便只算 v1 字段，约三成文档已在 800 字符/320 token 处被截断（657 字符 / 679 token）；`excerpt` 与 `commands` 靠后，长卡的部分信息未进向量。

## 2. 如果把 v2 字段拼入文档文本

| 方案 | token 中位数 | p90 | 最大 | >320 | >512 | >640 | >768 | >1024 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 当前 v1 文本（全体） | 262 | 441 | 604 | 679 | 75 | 0 | 0 | 0 |
| v1 + 全部 v2 字段（623 张卡） | 1079 | 1382 | 1726 | 623 | 623 | 612 | 577 | 371 |
| v1 + 仅 pitfalls/negative（623 张卡） | 722 | 925 | 1209 | 623 | 583 | 453 | 231 | 17 |

## 3. 建议

- **不建议只把 `max_length` 从 320 提到 512/640 就宣称 v2 进向量**：即使只拼 pitfalls/negative，当前 v2 卡中位已 722 token、p90 925、最大 1209；全量 v2 中位 1079、p90 1382、最大 1726，512/640 仍会截断大部分。
- 若目标是“pitfalls/negative 可被语义检索”：**`max_length >= 1024`**（p90 925、最大 1209；768 仍会截断 231/623 张），并只把 pitfalls/negative（+when 可选）拼入 `build_kb_text` 尾部；`doc_text_version` bump 为 `kbtext-v2`，全量重嵌（当前 2257 条约 30–40 分钟 CPU 编码）并重跑 old_eval/trap 回放/回归。
- 若目标是“整张 v2 卡片进向量”：`max_length >= 1280`（或 1536），全量重嵌 + 重评；旧卡本轮已补全 pitfalls/negative（见 `kb_stats.json`），文本膨胀会更大；如要全量 v2 入向量建议直接按 1280–1536 评估。
- 本次不改变 `build_kb_text` 与 `doc_text_version`：保留旧向量、320-token 约定与既有权重；v2 字段仍通过候选透传/`trap_candidates` 进入 Agent 上下文，不依赖向量。
- 若要执行 P2：先冻结 KB → bump `KB_TEXT_VERSION` → 全量 `build_index.py` → 同步插件/安装器/evaluate 的 `doc_text_version` 断言与 meta → 重跑 old_eval（2124/最终基线）与 trap 回放 → 新 release。预估 1–1.5 小时（编码 30–35 分钟 + 评测 5 分钟 + 文档/发布 20 分钟），且会使旧索引不兼容（需保留 v1 资产回滚）。
