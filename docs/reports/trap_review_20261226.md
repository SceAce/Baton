# Trap 防坑体系（D1–D3）实施与回放记录

日期：2026-12-26（Asia/Shanghai）｜分支：`feat/dsh-baton-layers`｜基线提交：`d609576`（历史已重写）（后续提交见 git log）

## 1. 目标与问题定义

本轮针对“**默认假阴性**”：Agent 把工具的一次空结果、非零退出、超时、截断或默认过滤当成“资源不存在”，从而放弃正确路线。目标是把“负结果不是事实”做成**常驻协议 + 工具提示 + 可检索卡片 + 可离线回放**四层，而不是只写一条提示词。

- **A. guidance 常驻协议**：`dsh-plugins/baton-layers/src/guidance.ts` 新增 `False-negative traps (all layers)` 段：检查 `exit_code/stderr/truncated/过滤参数`；用正交通道复核；Web 随机不存在路径基线/软404/200 二进制魔数；遇到症状用 `baton_fingerprint_match` 查 trap 卡；记录“在 X 条件下未找到”而非“不存在”。
- **B. 工具层 hints**：`baton_tool_run` 在 `ok:false`、超时、截断、Web scanner 空结果时返回 `hints[]`，不改变执行语义；4 个 Web fuzz 工具（ffuf/dirsearch/gobuster/feroxbuster）的 `prompt_usage` 更新为带具体坑点的说明（软404 基线、`--exclude-length`、`-e .zip` 带点、不要 `-fl/-fw` 杀二进制、gobuster 软404 默认 exit 1、ferox `--collect-backups` 默认不含 zip）。M2 的 `http_probe` 工具**暂不新增**，按 D4 计划先看回放/真实 session 结果再决定。
- **C. Trap 卡与候选透传**：7 张 `tech:trap-*` 卡（`tech_kind="trap"`），候选返回 `when/steps/verify/pitfalls/negative_result_checks/commands/highlights/trap_tags/difficulty/tech_kind/evidence_wp/review_status`。`highlights`/`verify` 不再因与 `steps`/`commands` 重复而被静默隐藏。
- **D. 回放评测**：`trap_registry.jsonl`（14 个 trap）+ `trap_cases.jsonl`（14 条，7 条 smoke）+ `scripts/eval/run_trap_eval.py`，覆盖 web/pwn/reverse/crypto/misc/forensics + cross。

## 2. 7 张 Trap 卡（`docs/reports/cards/trap_cards_20261226.jsonl`，已入 KB）

| 卡 ID | 方向 | 触发症状 | 核心复核 |
|---|---|---|---|
| `tech:trap-web-backup-source-recon` | web | fuzz 无结果 / 全 200 / 备份找不到 | 随机路径基线、软404 参数、二进制 200 保留、`xxd/file` 魔数、扩展名清单 |
| `tech:trap-false-negative-checklist` | cross | 任意工具空/非0/截断 | exit/stderr/truncated → 去过滤 → 正交通道 → 记录条件 |
| `tech:trap-reverse-extraction` | reverse | strings 无 flag / 反汇编不对 | UTF-16/编码、UPX/SMC、overlay、readelf/xxd、动态 dump |
| `tech:trap-pwn-triage` | pwn | checksec/ldd/gdb 矛盾或失败 | readelf/objdump、静态链接、libc、gdb 失败原因、seccomp、one_gadget 约束 |
| `tech:trap-crypto-oracle-encoding` | crypto | 无回显 / oracle 无反应 / 乱码 | raw bytes、多编码、多次采样、nonce 复用、RSA/格便宜初筛 |
| `tech:trap-forensics-hidden-data` | forensics | pcaps/zip/镜像“没有” | 全部端口/流、伪加密、隐藏流、尾部/覆盖层、多解析器 |
| `tech:trap-misc-stego-encoding` | misc | zsteg/steghide 无结果 | 全通道/位深、元数据、尾部、音频频谱/摩码、递归解码 |

每张卡均含 `when`、5–6 步 `steps`、`verify`、5–6 条 `pitfalls`、4–5 条 `negative_result_checks`、2–6 个 `trap_tags`、≥2 个 HTTPS `sources`、≥1 个 `commands` 与 4–5 条 `highlights`；`review_status="reviewed"`；`evidence_wp` 指向 `wp:CCB2026-Quals-ConfigCenter-2f0cbc0e`。

## 3. 回放基线（本次实测）

- 依赖：8090 嵌入服务（query 向量）、当前 KB/索引；不调用 qwen4。
- 命令：
  - `python3 scripts/eval/run_trap_eval.py --tier smoke`（7 条，目标 <15s）
  - `python3 scripts/eval/run_trap_eval.py --tier full`（14 条，目标 <5min）
- 结果（最终 2257 条 KB）：**smoke 7/7、full 14/14 通过；top1=14/14、top3=14/14；smoke 1.29s、full 1.77s**（最终基线 `trap_baseline.json`；冷缓存首跑 full 5.78s）。
- 用例类型：
  - Web：mock 软404 + `/www.zip` 二进制 200（1 行 zip 会被 `-fl 1` 误杀）+ 硬404 备份 + 扩展名/截断卡文断言；
  - Reverse：UTF-16LE 字符串（ASCII 扫描漏、UTF-16 扫描命中）；
  - Pwn：检索 + 卡片契约 + `one_gadget`/`ROPgadget` 症状；
  - Crypto：base64 编码（raw 扫描漏、解码命中）+ PRNG/nonce 复用检索；
  - Forensics：zip 尾部附加数据、pcap 非标准端口检索；
  - Misc：PNG 后附加 zip（offset>0，仍可解包）；
  - Cross：负结果清单卡契约（`exit_code/stderr/truncated/正交`）。
- 基线文件：`data/knowledge/eval/trap_baseline.json`（最终 2257 条 KB，`created_at=2026-12-26T06:59:42Z`，full 1.77s / 14 pass）。
- 注册表：`data/knowledge/trap_registry.jsonl`（14 项，含默认行为、复核方式、卡 ID、用例 ID、severity）。

## 4. 已验证的回归测试

- 插件单测：`cd dsh-plugins/baton-layers && node --test test/*.test.ts`，**95 passed**（新增：hints、v2 候选字段解析/透传与不隐藏 `highlights`、`doc_text_version` fail-closed、guidance Trap 协议）。
- Python：`python3 scripts/knowledge/test_kb_v2.py`（5 tests）、`python3 scripts/knowledge/test_release_tool.py`（8 tests）。
- 安装器 `--check-only` 增加：`index_sha256` / `doc_text_version` / `max_length` / `doc_text_max_chars` / `entry_doc_hashes` / `kb_stats.total_entries` 校验；指纹 smoke 增加 trap 卡查询与 v2 字段断言；trap smoke 自动执行。

## 5. 已知边界 / 下一步（D4）

- 回放是**离线确定性用例**，不替代真实赛事回放；目前未新增 `http_probe` 工具（M2），也未做真实站点软404/大输出复现；待真实 session（如 DASCTF 2026 冬季赛、ThinkPHP 会话）积累后评估。
- 旧 WP/tech 卡的 `pitfalls/negative_result_checks` 由 `enrich_card_v2.py` 补全（见 KB 报告）；未补的旧卡字段为空，候选会省略。
- `build_kb_text` 不变：trap 卡检索依靠 `title/summary/fingerprints/keywords`（已写入症状短语），不把 v2 字段进向量，避免 2069 条旧向量失效与 320-token 截断。
- guidance 中的 trap 协议较长；已压缩至一段，前后有 `baton_tool_run` 与固定版本引用规则。若模型上下文预算紧张，可把 `[guidance].enabled=false` 或缩短；默认开启。

## 后续（P1 检索）

- `baton_fingerprint_match` 在证据型查询（主候选无 trap 卡）时额外返回 `trap_candidates`（仅 `tech_kind=trap`，最多 3）与 `trap_query`；主 `candidates` 排序不变，不回退 trap 专项回放。实现与 2257 最终 KB 集成见 `docs/reports/trap_retrieval_20261226.md` 与 `post_reboot_live_20261226.md`。
