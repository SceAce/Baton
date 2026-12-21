# Baton 指纹嵌入模型评测报告

- 生成时间：2026-12-20T06:34:53Z
- 知识库：`/home/sceace/ProJect/Baton/data/knowledge/ctf_kb.jsonl`（512 条，sha256 `a9a01b44929e304e…`）
- 基础模型：`Qwen/Qwen3-Embedding-0.6B`（Apache-2.0）；微调模型 ID：`baton-ctf-qwen3-embedding-0.6b`
- 查询模板：`Instruct: Given a CTF challenge file fingerprint or description, retrieve the relevant CTF technique knowledge base entry.
Query:`
- 索引/文档向量：无 instruction 前缀，L2 归一化；评测 `max_length=320`，文档最多 800 字符
- 训练数据：`/home/sceace/ProJect/Baton/data/knowledge/fp_train.jsonl`；切分按 KB 条目，test 条目在训练中不可见

## 1. 数据集

| 集合 | 正例 | 负例 (OOD / ambiguous) | 说明 |
| --- | ---: | ---: | --- |
| dev | 1326 | 28 (20 / 8) | query types: content_clue=77, filename_only=77, fingerprint_clue=77, keyword_long=77, keyword_short=154, magic_clue=77, mixed_lang=77, natural_scenario=77, probe_alt=17, probe_full=154, probe_short=154, summary_paraphrase=154, typo=77, weak_short=77 |
| test | 1324 | 28 (20 / 8) | query types: content_clue=77, filename_only=77, fingerprint_clue=77, keyword_long=77, keyword_short=154, magic_clue=77, mixed_lang=77, natural_scenario=77, probe_alt=15, probe_full=154, probe_short=154, summary_paraphrase=154, typo=77, weak_short=77 |
| external eval_queries | 160 | 0 | targets by split: {'dev': 128, 'test': 32} |

## 2. 测试集检索指标（test，目标条目在训练中不可见）

| 方法 | Top-1 | Top-3 | Top-5 | MRR | 正例 top1 分数均值 | 负例 top1 分数均值 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 微调模型 (qwen3-embedding-0.6b-ctf) | 55.6% | 70.5% | 74.2% | 0.6425 | 0.4815 | 0.2216 |
| 基座 Qwen3-Embedding-0.6B | 36.3% | 49.3% | 54.1% | 0.4512 | 0.6439 | 0.4021 |
| 关键词基线 (keyword substring) | 68.5% | 79.0% | 83.3% | 0.7563 | 0.6592 | 0.2965 |
| TF-IDF 词法基线 | 54.1% | 66.8% | 71.3% | 0.6266 | 0.1839 | 0.1208 |

### 微调 vs 基座（test）

- Top-1：36.3% → 55.6% (+19.3 个百分点)
- Top-3：49.3% → 70.5% (+21.1 个百分点)
- MRR：0.4512 → 0.6425 (+0.1913)

## 3. 阈值校准（dev 校准 → test 验证）

阈值作用于 top-1 余弦分数：分数 ≥ 阈值才返回候选，否则拒识（空结果）。`balanced` 取 dev 上平衡准确率最高的阈值；`fpr5` 为 dev 负例误接受率 ≤ 5% 下正例接受率最高的阈值。

| 方法 | 阈值策略 | 阈值 | dev 正例接受率 | dev 负例拒识率 | test 正例接受率 | test 正确接受率 | test 负例拒识率 | test OOD 拒识率 | test ambiguous 拒识率 | 返回候选精确率 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 微调模型 (qwen3-embedding-0.6b-ctf) | balanced | 0.298 | 95.9% | 82.1% | 95.9% | 54.8% | 75.0% | 100.0% | 12.5% | 57.2% |
| 微调模型 (qwen3-embedding-0.6b-ctf) | fpr5 | 0.387 | 78.9% | 96.4% | 77.6% | 50.3% | 89.3% | 100.0% | 62.5% | 64.8% |
| 基座 Qwen3-Embedding-0.6B | balanced | 0.470 | 99.3% | 71.4% | 99.6% | 36.2% | 67.9% | 95.0% | 0.0% | 36.4% |
| 基座 Qwen3-Embedding-0.6B | fpr5 | 0.668 | 31.8% | 96.4% | 32.7% | 21.3% | 100.0% | 100.0% | 100.0% | 65.1% |
| 关键词基线 (keyword substring) | balanced | 0.367 | 83.9% | 78.6% | 85.8% | 57.9% | 67.9% | 75.0% | 50.0% | 67.5% |
| 关键词基线 (keyword substring) | fpr5 | 0.616 | 61.5% | 100.0% | 60.7% | 47.9% | 100.0% | 100.0% | 100.0% | 78.9% |
| TF-IDF 词法基线 | balanced | 0.125 | 59.7% | 85.7% | 59.2% | 43.0% | 57.1% | 50.0% | 75.0% | 72.6% |
| TF-IDF 词法基线 | fpr5 | 0.149 | 47.7% | 96.4% | 46.8% | 36.2% | 75.0% | 70.0% | 87.5% | 77.4% |

### 建议配置

- 推荐 `BATON_FINGERPRINT_MODEL=baton-ctf-qwen3-embedding-0.6b`
- 推荐 `BATON_FINGERPRINT_INDEX=/home/sceace/ProJect/Baton/data/knowledge/embeddings.jsonl`（若索引已构建）
- 服务端点：`http://127.0.0.1:8090`（`serve_embeddings.py` 默认自动加查询 instruction）
- 推荐 `BATON_FINGERPRINT_MIN_SCORE=0.298`（dev 平衡准确率最优）；更保守可用 `0.3865`（dev FPR ≤ 5%）；默认本地 `min_score=0.28` 对余弦模型通常偏低，建议显式设置。

- test 上阈值为 0.298 时：正例接受率 95.9%、负例拒识率 75.0%、OOD 拒识率 100.0%、返回候选精确率 57.2%。
- 保守阈值 0.387（dev FPR≤5%）对应的 test 正例接受率 77.6%、负例拒识率 89.3%。
- 若实际使用时误报代价高，选 fpr5 阈值；若漏检代价高，选 balanced 阈值。

## 4. 按查询类型（test，Top-1 / Top-3 / MRR / 数量）

| 查询类型 | 微调 Top-1 | 微调 Top-3 | 微调 MRR | 基座 Top-1 | 基座 Top-3 | 基座 MRR | 数量 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| content_clue | 70.1% | 85.7% | 0.7792 | 64.9% | 77.9% | 0.7367 | 77 |
| filename_only | 2.6% | 7.8% | 0.0714 | 0.0% | 3.9% | 0.0368 | 77 |
| fingerprint_clue | 57.1% | 68.8% | 0.6500 | 41.6% | 58.4% | 0.5085 | 77 |
| keyword_long | 85.7% | 96.1% | 0.9109 | 63.6% | 81.8% | 0.7426 | 77 |
| keyword_short | 52.6% | 73.4% | 0.6435 | 32.5% | 47.4% | 0.4274 | 154 |
| magic_clue | 22.1% | 26.0% | 0.2681 | 10.4% | 11.7% | 0.1377 | 77 |
| mixed_lang | 53.2% | 72.7% | 0.6552 | 20.8% | 36.4% | 0.3212 | 77 |
| natural_scenario | 54.5% | 74.0% | 0.6631 | 24.7% | 35.1% | 0.3361 | 77 |
| probe_alt | 66.7% | 80.0% | 0.7596 | 53.3% | 66.7% | 0.6214 | 15 |
| probe_full | 56.5% | 81.8% | 0.7001 | 27.3% | 46.1% | 0.3923 | 154 |
| probe_short | 76.6% | 90.9% | 0.8430 | 42.2% | 55.8% | 0.5169 | 154 |
| summary_paraphrase | 76.6% | 89.6% | 0.8305 | 70.8% | 82.5% | 0.7801 | 154 |
| typo | 59.7% | 76.6% | 0.6970 | 33.8% | 49.4% | 0.4431 | 77 |
| weak_short | 13.0% | 16.9% | 0.1711 | 9.1% | 16.9% | 0.1410 | 77 |

## 5. 负例（未命中）分数分布

| 方法 | 负例类型 | 数量 | 均值 | 最大 | 最小 | 最常见误匹配 kb_id |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| 微调模型 (qwen3-embedding-0.6b-ctf) | ambiguous | 8 | 0.3512 | 0.4003 | 0.2956 | ctfwiki:pwn/browser/chrome/js-engine/mutable-heap-numbers(2), ctfwiki:executable/elf/structure/sections(1), ctfwiki:reverse/platform/windows/unpack/unpack-dll(1) |
| 微调模型 (qwen3-embedding-0.6b-ctf) | ood | 20 | 0.1698 | 0.2274 | 0.1153 | ctfwiki:pwn/linux/kernel-mode/aim/dos(2), ctfwiki:pwn/virtualization/basic-knowledge/io-virtualization(1), ctfskill:ctf-malware/pe-and-dotnet.md(1) |
| 基座 Qwen3-Embedding-0.6B | ambiguous | 8 | 0.6168 | 0.6558 | 0.5621 | ctfwiki:misc/prefix(4), ctfskill:ctf-misc/SKILL.md(2), ctfskill:ctf-crypto/stream-ciphers.md(1) |
| 基座 Qwen3-Embedding-0.6B | ood | 20 | 0.3162 | 0.5109 | 0.1841 | ctfskill:ctf-similar-search/SKILL.md(2), ctfwiki:pwn/linux/user-mode/heap/ptmalloc2/house-of-roman(2), ctfskill:ctf-misc/ctfd-navigation.md(2) |

## 6. 外部 eval_queries.jsonl 评测

- 文件：`data/knowledge/eval_queries.jsonl`，保留 160 条（来源统计：{'dev': 128, 'test': 32}）。

| 方法 | 子集 | 数量 | Top-1 | Top-3 | MRR |
| --- | --- | ---: | ---: | ---: | ---: |
| 微调模型 (qwen3-embedding-0.6b-ctf) | all | 160 | 90.6% | 98.1% | 0.9468 |
| 微调模型 (qwen3-embedding-0.6b-ctf) | dev | 128 | 89.1% | 97.7% | 0.9374 |
| 微调模型 (qwen3-embedding-0.6b-ctf) | test | 32 | 96.9% | 100.0% | 0.9844 |
| 基座 Qwen3-Embedding-0.6B | all | 160 | 81.2% | 91.9% | 0.8730 |
| 基座 Qwen3-Embedding-0.6B | dev | 128 | 82.0% | 92.2% | 0.8795 |
| 基座 Qwen3-Embedding-0.6B | test | 32 | 78.1% | 90.6% | 0.8469 |
| 关键词基线 (keyword substring) | all | 160 | 69.4% | 81.9% | 0.7723 |
| 关键词基线 (keyword substring) | dev | 128 | 71.9% | 82.8% | 0.7903 |
| 关键词基线 (keyword substring) | test | 32 | 59.4% | 78.1% | 0.7002 |
| TF-IDF 词法基线 | all | 160 | 81.9% | 92.5% | 0.8740 |
| TF-IDF 词法基线 | dev | 128 | 81.2% | 93.0% | 0.8712 |
| TF-IDF 词法基线 | test | 32 | 84.4% | 90.6% | 0.8852 |

## 7. 微调模型 test 错误样例（Top-1 未命中）

| 查询类型 | 目标 kb_id | 预测 kb_id | 目标分数 | 预测分数 | 查询片段 |
| --- | --- | --- | ---: | ---: | --- |
| weak_short | ctfwiki:crypto/streamcipher/prng/problem | ctfwiki:crypto/classical/introduction | 0.1405 | 0.5822 | 古典密码 |
| keyword_short | ctfwiki:crypto/streamcipher/prng/problem | ctfwiki:crypto/streamcipher/prng/intro | 0.2060 | 0.5959 | prng 资料 |
| weak_short | ctfskill:ctf-pwn/scripts/seccomp_orw_generator.py | ctfwiki:executable/elf/structure/basic-info | 0.1748 | 0.5577 | ELF 程序 |
| keyword_short | ctfwiki:misc/archive/zip | ctfwiki:pwn/linux/user-mode/heap/ptmalloc2/large-bin-attack | 0.1406 | 0.5203 | bin |
| weak_short | ctfwiki:pwn/virtualization/qemu/exploitation/tricks/qemu-monitor | ctfwiki:executable/elf/structure/basic-info | 0.2207 | 0.5577 | ELF 程序 |
| magic_clue | ctfwiki:pwn/browser/chrome/js-engine/ignition | ctfwiki:executable/pe/pe-excutable | 0.0666 | 0.4025 | 文件头字节为 a7 0d 0d 0a 00 00 00 00，请判断可能的文件类型和考点 |
| weak_short | ctfskill:ctf-pwn/pwnable-tw/criticalheap_pp.md | ctfwiki:executable/elf/structure/basic-info | 0.2218 | 0.5577 | ELF 程序 |
| weak_short | ctfwiki:crypto/hash/attack | ctfwiki:crypto/classical/introduction | 0.2472 | 0.5822 | 古典密码 |
| magic_clue | ctfskill:ctf-pwn/pwnable-tw/babystack.md | ctfwiki:misc/archive/rar | 0.0938 | 0.4276 | 文件头字节为 7f 45 4c 46 01 01 01 00，请判断可能的文件类型和考点 |
| magic_clue | ctfskill:ctf-pwn/pwnable-tw/re_alloc.md | ctfwiki:misc/archive/rar | 0.0848 | 0.4183 | 文件头字节为 7f 45 4c 46 02 01 01 00，请判断可能的文件类型和考点 |
| weak_short | ctfskill:ctf-web/auth-jwt.md | ctfwiki:web/php/php | 0.1335 | 0.4669 | 看看这个 php 文件 |
| magic_clue | ctfwiki:pwn/linux/user-mode/heap/ptmalloc2/tcache-attack | ctfwiki:misc/archive/rar | 0.0866 | 0.4183 | 文件头字节为 7f 45 4c 46 02 01 01 00，请判断可能的文件类型和考点 |
| filename_only | ctfwiki:pwn/hardware/cpu/side-channel/prefetch | ctfwiki:pwn/linux/kernel-mode/defense/detection/canary | 0.0861 | 0.4123 | 文件 task_binary，没有别的提示 |
| magic_clue | ctfskill:ctf-pwn/pwnable-tw/death_note.md | ctfwiki:misc/archive/rar | 0.1006 | 0.4183 | 文件头字节为 7f 45 4c 46 02 01 01 00，请判断可能的文件类型和考点 |
| weak_short | ctfwiki:pwn/hardware/cpu/side-channel/prefetch | ctfwiki:pwn/linux/kernel-mode/defense/detection/canary | 0.1025 | 0.4199 | 文件 task_binary |

## 8. 复现与说明

- 复现命令见 `scripts/fingerprint/README.md`；`seed` 固定为数据集生成时的配置。
- 索引向量四舍五入到 6 位小数，余弦相似度在 Rust 侧计算；查询向量由 `serve_embeddings.py` 同样取 6 位小数。
- 阈值结论来自合成数据；接入真实题目后建议用实际指纹日志复核 `min_score`。
