# P1 轮次：工具层 / 检索层 / 评测与 P2 评估

日期：2026-12-26（12:00–）｜分支：`feat/dsh-baton-layers`｜基于 `a2b4952`（上轮 release tag `47609ff`；历史因脱敏已重写）

本轮按“P0 续跑 + 旧卡补全，P1 工具/检索/评测并行，P2 先评估”推进；子任务与负责人：

| 子任务 | 负责人 | 状态 | 主要产物 |
|---|---|---|---|
| P0 WP 续跑（161 篇） | lead + qwen4 | 完成：161/161（2023:59/2024:65/2025:25/2026:12） | `scrape/hardwp/cards_v2.jsonl` → `data/knowledge/ctf_kb.jsonl` |
| P0 旧卡补全（tech 163 / WP 272 pitfalls/negative） | lead + qwen4 | 完成：tech 163/163、WP 272/272（6 张失败重试补齐） | `scripts/knowledge/enrich_card_v2.py`（新增 `--only-missing`、`--batch-size`、`--no-think`） |
| P1 工具（extra_args / pcap / dialogue） | `p1-tools` | 完成 | `src/tools.ts`、`scripts/tools/pcap_triage.py`、`src/llm.ts`、安装器 preflight |
| P1 检索（证据→症状 trap 补检索） | `p1-retrieval` | 完成 | `src/fingerprint/trap_suggest.ts`、`trap_candidates`/`trap_query` |
| P1 评测（old_eval 回归） | `eval-retrieval` | 2124 初稿完成，最终 KB 重跑 | `docs/reports/eval_2124_20261226.md` |
| P2 评估（doc_text v2 / max_length） | lead | 分析完成，未改索引 | `docs/reports/p2_doc_text_v2_analysis_20261226.md` |

## 1. P1 工具层

### 1.1 受控 `extra_args`（解决 CTF2 P1-3）
- `baton_tool_run` 支持可选 `input.extra_args: string[]`，**仅** ffuf/gobuster/dirsearch/feroxbuster；按工具独立白名单校验 flag 与值格式；拒绝未知 flag、孤立位置参数、缺值、超长/超项与 shell 元字符（空白、`;`、`$`、反引号、`|`、`<`、`>`、`&`、引号、括号、反斜杠、控制字符）；校验后逐 token 用 `escapeShellArg` 追加到模板末尾。
- 白名单按工具实际语义校准：ffuf `-ac/-e/-fs/-fl/-fw/-fc`（**ffuf 的 `-x` 是代理，不进白名单；用 `-e`**，也没有 `--exclude-length`，用 `-fs`）；gobuster `--exclude-length/--xl/-x/--extensions/--force`；dirsearch `-e/-f/-x/--exclude-status`；ferox `-x/-B/-C`。
- 工具描述、hints、4 个 Web 工具的 `prompt_usage`、catalog 与本机 `tools.toml` 同步；白名单外参数明确提示用 bash。
- 验证：`test/extra_args.test.ts` 9 pass；真实 ToolManager 渲染 `ffuf ... '-ac' '-e' '.zip,.bak'`；ffuf `-x`/checksec `extra_args` 被拒。

### 1.2 只读 `pcap_triage`
- 新增 `scripts/tools/pcap_triage.py`（755 行）：classic pcap 纯 Python 解析（LE/BE、微秒/纳秒、Ethernet/VLAN/Raw IP/SLL/SLL2/loopback、IPv4/IPv6、TCP/UDP/ICMP、DNS 压缩指针、HTTP 首行/头、方向载荷预览、ASCII+UTF-16LE strings），pcapng 回退 scapy；**只读、不写盘、不联网、不执行包内容**（pcapng 时把 XDG cache/config/data 指向 `/dev/null`）。
- 模式：`overview|conversations|streams|dns|http|strings`；默认限制 `--max-packets 50000`、`--max-seconds 20`、`--top 20`、输出 256KiB；触达上限显式标 `reached`/`limit_note`；错误中文 + exit 2。
- catalog 条目 + `configure_tools.py` 的 `script` 支持 → 生成 wrapper `wrappers/pcap-triage`；本机 `tools.toml` 39 个 local tools（备份 `tools.toml.bak-p1-20261226-120130`）。既有安装需 `--force-config` 或直接跑 `configure_tools.py` 才会新增该工具。
- 验证：`test/pcap_triage.test.ts` 12 pass（合成 6 包 pcap 的 6 个 mode、IPv6/VLAN/TCP-DNS/畸形 DNS、`python3 -S` 无 scapy、只读/mtime/目录不变、错误路径）；本机经真实 `tools.toml`/ToolManager + wrapper 执行 overview 成功。

### 1.3 dialogue `/v1` 自动归一化 + 安装器 preflight（解决 CTF2 P0-1）
- `normalizeDialogueBaseUrl`：`https://host`、`https://host/` → `https://host/v1`；`/v1`、`/v1/`、`/api` 保持；仅用于 legacy dialogue，provider 语义不变；不打印 key。
- `routerFromDialogueConfig` 应用归一化；`normalizeChatUrl(..., 'legacy_dialogue')` 根路径 → `/v1/chat/completions`。
- 安装器 preflight：仅当 `[dialogue]` 有 api_key（或 env）+ base_url 时 `GET <normalized>/models`（5s、不跟随重定向、不输出 key/响应体）；200→OK，401/403/超时→WARN（不阻断）；`--skip-dialogue-preflight` / `BATON_SKIP_DIALOGUE_PREFLIGHT=1` 可跳过。
- 本机 `--check-only --profile web --skip-tests` 实测：`OK dialogue preflight: GET https://www.aivalux.com/v1/models -> HTTP 200`，全部自动校验通过。
- 本地 `config.toml` 的 `[dialogue].base_url` 已从 `https://www.aivalux.com` 修为 `https://www.aivalux.com/v1`（备份 `config.toml.bak-*`，600 权限）。

## 2. P1 检索层：证据→症状 trap 补检索

- `FingerprintResult` 新增 `trap_candidates?: FingerprintCandidate[]`、`trap_query?: string`；`FingerprintConfig` 新增 `trap_supplement`（默认 true）、`trap_timeout_ms`（默认 8s，且不超主 timeout）；`config.ts` 已支持解析这两个键；`matchText/matchMaterial` 新增可选 `{trapSupplement?: boolean}`。
- 新 `trap_suggest.ts`：识别 6 领域与证据信号/显性症状；症状查询 `TRAP_DOMAIN_QUERIES`；`mergeTrapQuery` 把症状放在前面 + `证据线索: <≤240字>`；仅当主检索成功、非显性症状、主候选无 trap、`trap_supplement !== false` 时做**一次**独立补检索（走当前 mode；local_model 用独立 router + 收紧 timeout）；只把 `tech_kind=trap` 放入 `trap_candidates`（top 3，去重/排除主候选）；失败/超时吞掉，不影响主结果；`external_calls`/`usage` 如实记账。
- 主 `candidates` **排序完全不变**（测试逐字段与关闭补检索时一致）。
- auto fingerprint 使用 `matchText(..., { trapSupplement:false })`，避免二次嵌入超出 4s peek 预算；`baton_fingerprint_peek` 仅主候选，需要 trap 卡时用 `baton_fingerprint_match`（工具描述/guidance 已说明）。
- 验证：
  - `test/fingerprint_trap_suggest.test.ts` 12 pass（领域/症状、仅 trap、去重、超时/500、主失败不补、local/keyword/local_model/embedding、per-call false、usage 记账）；全量 **129 tests / 129 pass**。
  - 2124 KB/8090 集成：`level0 checksec No RELRO No PIE callsystem…` → 主 `tech:pwn-ret2text` 0.513 + `trap_candidates` `tech:trap-pwn-triage` 0.624；`Dangerous RSA n e=3 c` → `trap-crypto-oracle-encoding` 0.642；`voip pcap` → `trap-forensics-hidden-data` 0.592；`ThinkPHP 6.0.0RC4 /www.zip` → `trap-web-backup-source-recon` 0.635 + `trap-false-negative-checklist` 0.408；症状查询 `fuzz 扫不到 www.zip 备份 软404` 不重复补检索；`external_calls` 2/1 如实。

## 3. P1 评测：old_eval 回归（详见 `eval_2124_20261226.md`）

2124 快照（55 张新卡）：
- Top-1 85.62%（137/160）、Top-3 96.88%（155/160）、MRR 0.9130；与 2069 持平（MRR -0.0014）。
- **0 条 old query 的 Top-1/Top-3 被 2124 新卡抢走/退步**；仅 3 条 rank 后移（r2→3、r4→5、r50→53）。
- 1957→2069 才是主要退步（Top-1 89.38→85.62，6 条被 112 张 tech 卡中的 4 张抢 top1）；与 2124 新卡无关。
- 7 张 trap 卡在 old_eval 仅 1 次 Top-3（目标仍 Top1）、无退步；专项回放 full 14/14。
- 已由 `eval-retrieval` 在 2257 最终 KB 重跑并更新 `eval_2124_20261226.md`（见上表）；meta 同步与 live 复验见 `post_reboot_live_20261226.md`。

## 4. P2 评估（详见 `p2_doc_text_v2_analysis_20261226.md`）

- 现状 v1（800 字符/320 token）下 **657/2257** 文档已触 800 字符上限；按 tokenizer 算 **679/2257** > 320 tokens。
- 若把 v2 字段拼入文档：全量 v2 文本（623 张）中位 **1079 tokens**（p90 1382、最大 1726）；仅拼 pitfalls/negative 中位 **722**（p90 925、最大 1209）——**320→512/640 不足以容纳 v2**，仅 pitfalls/neg 需 `max_length>=1024`，全量 v2 需 1280–1536，并 bump `doc_text_version` + 全量重嵌/重评。
- 本轮不 bump：保留旧向量/320 约定；v2 通过候选透传与 `trap_candidates` 进入上下文。若决定做，预估 1–1.5h（全量编码 30–35 分钟 + 评测/回归/文档/发布）；可作为下一轮独立 release。

## 5. 验证汇总（最终 KB 2257 条）

- 插件全量：**129 passed / 0 failed**（原 95 + P1 新增 34：extra_args 9、pcap 12、trap_suggest 12、dialogue 1）。
- 安装器 `--check-only --profile web --skip-tests`：KB/index/meta=**2257**、39 tools、8090 健康、指纹 smoke、Trap 卡+v2、Trap replay 7/7、dialogue preflight 200，全部通过（14:38 与独立复验子代理 14:54–14:59 各复跑一次）。
- `bash -n scripts/install-dsh-baton-layers.sh`、`python3 -m py_compile scripts/tools/pcap_triage.py scripts/knowledge/enrich_card_v2.py scripts/knowledge/extract_wp_v2.py` 通过；`git diff --check` 通过。
- 最终 KB 冻结：`build_index.py --reuse-index`（`reused=2257 encoded=0`，meta `kb_sha256=e6ab561678ebada515be2bfab5c7f2055c6545efba13fd4bc0767387520d56e8`）、`refresh_artifacts --write`（errors=0/flag=0）、Trap 回放 full 14/14（最终基线 1.77s，见 `trap_baseline.json`）、installer check-only 通过（KB/index/meta 2257、39 tools、dialogue preflight 200、trap smoke 7/7）、live 复验见 `post_reboot_live_20261226.md`；`kb_stats.json`：pitfalls/neg 非空 623 条。

## 6. 遗留/风险

- 现有安装若不加 `--force-config` 不会自动新增 `pcap_triage`/新 prompt_usage（README 已注明）。
- `baton_fingerprint_peek` 不返回 `trap_candidates`（auto 为避免 2 次嵌入故意关闭）；需要时用 match。
- `pcap_triage` 不完整重组 TCP 流；HTTP/DNS 摘要基于载荷包；pcapng 需 scapy（缺失时 classic 仍可用）。
- embedding 模式一次携带全 KB 文档超过 8090 单请求上限（>512），属既有架构限制；local_model 不受影响。
- P2 未执行：若需要 v2 进向量，需按 §4 单独排期。
