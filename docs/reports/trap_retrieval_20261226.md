# P1 检索：证据 → 症状 trap 补检索验证（2026-12-26）

> **后续状态（14:35 已解决）**：最终 KB 2257 的 meta 已同步（`kb_sha256=e6ab5616…`），真实配置不再 fail-closed；证据查询 live 结果见 `post_reboot_live_20261226.md` §3。文中“阻断/需 lead 处理”为 14:15 的中间快照；`config.ts` 已支持 `trap_supplement`/`trap_timeout_ms`，guidance/工具描述已补齐。

任务：task-2（写范围 `src/types.ts`、`src/fingerprint/index.ts`、新增 `src/fingerprint/trap_suggest.ts`、新增 `test/fingerprint_trap_suggest.test.ts`；本报告为额外允许新增的单个文件）。
验证对象：**最终 2257 条 KB**（`data/knowledge/ctf_kb.jsonl`）+ 预计算索引（`data/knowledge/embeddings.jsonl`，2257 条，`doc_text_version=kbtext-v1`）+ 本机 8090 嵌入服务，只读调用（2026-12-26 14:12 最终 KB 复验；2124 首轮数据保留在消息/报告历史中）。

## 改动

- `dsh-plugins/baton-layers/src/types.ts`
  - `FingerprintResult` 新增可选字段 `trap_candidates?: FingerprintCandidate[]`、`trap_query?: string`。
  - `FingerprintConfig` 新增可选开关 `trap_supplement?: boolean`（默认开启）、`trap_timeout_ms?: number`（默认上限 8s）。
  - 新增 `FingerprintMatchOptions { trapSupplement?: boolean }`，作为 `matchText` / `matchMaterial` 的可选第三参。
- 新增 `dsh-plugins/baton-layers/src/fingerprint/trap_suggest.ts`
  - 领域/证据识别：web / pwn / reverse / crypto / misc / forensics（带权重与 tie-break，阈值 2）。
  - 明显症状识别：软 404、找不到/无结果/扫不到、被过滤/误杀、退出码、`strings 找不到`、UPX、padding oracle、伪加密、zsteg、工具说没有、工具失败/反汇编不对、没反应等。
  - 每个领域一个可复用的症状查询 `TRAP_DOMAIN_QUERIES`；`trap_query` 即该查询。
  - `mergeTrapQuery`：症状词在前 + `证据线索: <≤240 字原始证据>`，避免长证据把症状挤出 320 token 窗口。
  - `collectMaterialEvidence`：从 `text`、`probe.notes`、自定义 probe 字符串、filename/kind、可选 `local_text` 提取证据。
  - `selectTrapCandidates`：仅保留 `tech_kind === 'trap'`，按 kb_id 去重、剔除主候选已有 id、按分数取 top 3。
  - `trapTimeoutMs` / `trapConfigFor`：补检索默认 8s 上限（且不超主 `timeout_secs`），候选池扩到 32 以便过滤 trap 前不被主 `max_candidates=3` 截断（`trap_candidates` 再截到 top 3）。
- `dsh-plugins/baton-layers/src/fingerprint/index.ts`
  - `matchText(text, policy, options?)` / `matchMaterial(input, policy, options?)` 新增可选第三参 `options?: { trapSupplement?: boolean }`（默认 `true`；`false` 时本次调用不补检索、不返回 `trap_query`/`trap_candidates`；配置级 `trap_supplement=false` 仍是全局关闭，per-call `true` 不能覆盖它）。两参旧调用完全兼容。
  - 主流程（含 fusion）之后调用一次 `applyTrapSupplement`：
    - 主失败/超时（error/unconfigured/timeout）不补检索；`trap_supplement=false` 不补检索。
    - 主 `candidates` 已含 trap 卡，或查询已含明显症状 → 不补检索（仍返回 `trap_query` 建议）。
    - 否则按当前 `mode` 做**一次**补检索（local 关键词 / embedding / local_model；local_model 用独立 router + 收紧的 timeout，保证可中止/有界），查询 = 症状查询 + 证据线索。
    - 仅把补检索结果中 `tech_kind === 'trap'` 的候选写入 `trap_candidates`；主 `candidates`/`status`/`backend`/`error` 原样保留。
    - 补检索异常/超时/失败被吞掉，不影响主结果；成功时累加 `external_calls` 并合并 `usage`（calls/tokens/cost）。
  - `matchMaterial` 的 trap 候选保留 `material_version_id`。
- 新增 `dsh-plugins/baton-layers/test/fingerprint_trap_suggest.test.ts`（12 个用例，含 mock 嵌入服务）。

## 设计要点

- **不改变主排序**：补检索是第二条独立通道，结果只进 `trap_candidates`；测试逐字段 `deepEqual` 主 `candidates` 与关闭补检索时一致。
- **只在证据型查询补**：查询不带领域证据（如 `alpha beta`、纯 `工具说没有`）不补；已含症状（`fuzz 扫不到 … 软404`、`strings 找不到 flag`、`padding oracle`、`伪加密`、`zsteg`、`UPX`）不补；主候选已有 trap 不补。每次最多 1 次额外调用；延迟敏感的内部调用（如 auto fingerprint）可传 `{ trapSupplement: false }` 恢复单次调用。
- **诊断辅助**：`trap_query` 在主结果非失败且识别到领域时返回（即使跳过补检索），可直接作为下一次 `text` 查询；主失败/禁用时不返回。
- **开销与健壮性**：默认 8s 补检索预算；失败时 `external_calls`/`usage` 保持主调用口径（不虚报）；成功时如实 +1 次调用并合并 usage。

## 集成验证（最终 KB 2257 / 8090，2026-12-26 最终复验）

用生产同款加载方式（`loadAppConfig` → `ModelRouter` → `FingerprintService`，配置即 `~/.dsh/config/baton-layers/config.toml`：`local_model`、`min_score=0.35`、`max_candidates=3`、`fusion=false`），对比默认开启与 `trap_supplement: false` 两次只读调用。**所有查询主 `candidates` 与关闭补检索时完全一致（JSON 相等）**，排序/分数/条数均未变；2257 新增 WP 仅使个别查询的 top2/top3 出现新 WP，未影响 trap 结果。

> **复验说明（重要）**：复验时另有一个 WP 旧卡补全任务（`enrich_card_v2.py --prefix wp: --fields pitfalls,negative_result_checks`，14:09:40 起，进程仍在运行）在写 `ctf_kb.jsonl`，且 `embeddings.meta.json` 的 `kb_sha256` 仍为 13:32 建索引时的值（`4ab32e…`），直接走真实配置会 fail-closed 报 `索引与当前知识库版本不一致`（见文末“最终 KB 复验发现”）。已核对：2257 条 `entry_doc_hashes` 与当前 KB 的 `build_kb_text` **0 条差异**（v2 字段不进 doc text），索引向量完全有效。因此本次用 `/tmp/trap2257` 只读快照（KB 副本 + 仅把 meta 的 `kb_sha256` 刷成快照 KB 哈希，实库 KB/index 未改）完成检索验证；刷新实库 meta 后即可在真实路径得到同样结果。

| 查询 | 主 top1（分数） | `trap_candidates` | `trap_query` | external_calls 开/关 |
| --- | --- | --- | --- | --- |
| `level0 checksec No RELRO No PIE callsystem vulnerable_function` | `tech:pwn-ret2text` (0.513) | `tech:trap-pwn-triage` (0.624) | `checksec ldd 静态链接 误导 seccomp gdb 失败 工具说没有` | 2 / 1 |
| `Dangerous RSA n e=3 c` | `tech:crypto-rsa-wiener` (0.472) | `tech:trap-crypto-oracle-encoding` (0.642) | `RSA 小指数 共模 填充 oracle 没反应 编码 nonce 复用 随机数 工具没有结果 格 LLL` | 2 / 1 |
| `voip pcap` | `wp:2025-qwbs9-quals-6.0-8f13bfd7` (0.474) | `tech:trap-forensics-hidden-data` (0.592)、`tech:trap-misc-stego-encoding` (0.373) | `pcap 非标准端口 zip 伪加密 隐藏数据 文件尾部` | 2 / 1 |
| `strings 找不到 flag` | `tech:trap-reverse-extraction` (0.382)（top2 新增 `wp:2023-Hackergame-更深更暗` 0.367） | （未补检索；主候选已含 trap，`trap_candidates` 缺省） | `strings 找不到 flag UTF-16 UPX 反汇编不对 覆盖层` | 1 / 1 |
| `ThinkPHP 6.0.0RC4 /www.zip` | `tech:php-deser-thinkphp` (0.469) | `tech:trap-web-backup-source-recon` (0.635)、`tech:trap-false-negative-checklist` (0.408) | `fuzz 扫不到 备份 www.zip 软404 二进制 200` | 2 / 1 |
| `pcap 流量 voip`（补充） | `wp:2025-qwbs9-quals-6.0-8f13bfd7` (0.499) | `tech:trap-forensics-hidden-data` (0.608)、`tech:trap-misc-stego-encoding` (0.375) | 同 forensics | 2 / 1 |
| `n=123 e=3 c=456`（补充） | `tech:crypto-rsa-common-attacks` (0.408)（top2 新增 `wp:2023-N1CTF-e20k` 0.395） | `tech:trap-crypto-oracle-encoding` (0.638) | 同 crypto | 2 / 1 |
| `fuzz 扫不到 www.zip 备份 软404`（症状） | `tech:trap-web-backup-source-recon` (0.635) | （未补检索，避免重复） | 同 web | 1 / 1 |
| `pad 图片 隐写 zsteg 没有结果`（症状） | `tech:trap-misc-stego-encoding` (0.526) | （未补检索） | 同 misc | 1 / 1 |
| `matchMaterial`：`level0`（elf；probe.notes 含 checksec/callsystem） | `tech:pwn-ret2libc` (0.537) | `tech:trap-pwn-triage` (0.557)，保留 `material_version_id=mat-integration-2257` | 同 pwn | 2 / 1 |

说明：8090 有查询 LRU 缓存，`duration_ms` 不具代表性；额外调用以 `external_calls` 2/1 与 8090 `/health.requests` 增量为准。所有 `trap_candidates` 均通过 `min_score=0.35` 过滤、带完整卡片字段（`when`/`steps`/`commands`/`trap_tags` 等）、`tech_kind === 'trap'`，最多 3 条。

### auto 路径 2257 复验（`{ trapSupplement: false }` 单次调用）

以 `FingerprintAutoCache` 复刻 `src/index.ts:257` 的 `matchText(digest, policy, { trapSupplement: false })`：

- `level0 checksec …` digest（证据型）：`tick` 后 8090 `/health.requests` 增量 **1**（`external_calls=1`，无 `trap_query`/`trap_candidates`），`peek` 命中缓存 0 额外请求，snapshot `status=ok`、3 条候选、top1 `tech:pwn-ret2text`。
- 对照：同型 digest 传 `{ trapSupplement: true }` 时为 **2** 次请求（`external_calls=2`、`trap_candidates=1`、`trap_query` crypto）——说明 auto 的单次调用确由 per-call 选项生效，而非 8090 缓存假象（`cache_hits` 亦计数）。

### 最终 KB 复验发现（阻断，需 lead 处理；未改 src/KB/index）

- 真实配置当前在 `local_model` 下 fail-closed：`无法加载本地模型指纹索引：索引与当前知识库版本不一致（索引记录 4ab32efd…，当前 9b16823b/2fb4…）`，`external_calls=0`、无候选。
- 原因：`data/knowledge/embeddings.meta.json` 的 `kb_sha256` 是 13:32 建索引时的 KB 哈希；14:09:40 起 `enrich_card_v2.py --prefix wp: --fields pitfalls,negative_result_checks`（pid 10877，约 200 张 WP 待补）持续写 `ctf_kb.jsonl`，KB 字节变化但 **2257 条 doc hash 与索引 0 差异**，向量仍有效。
- 可执行修复（建议按序）：
  1. 等 enrich 结束（`ps -p 10877` 退出、`scrape/logs_enrich_wp_resume.log` 收尾）。
  2. `/home/sceace/Tools/Model/fp-venv/bin/python scripts/fingerprint/build_index.py --reuse-index`（必须用带 torch 的 `fp-venv`；系统 `python3` 会在 `import torch` 处 `ModuleNotFoundError`）。已在 `/tmp` 快照干跑验证：`reuse: 2257/2257 vectors unchanged`、`all document hashes unchanged; no model encode needed`、`reused=2257 encoded=0`，重写后的索引字节 sha 不变（`e8915954…`），`embeddings.meta.json.kb_sha256` 更新为新 KB 哈希（快照为 `9b16823b…`）。
  3. 用真实配置重跑本表即可（预期与上表一致）；如暂不能跑 build_index，也可仅把 meta 的 `kb_sha256` 更新为当时 `sha256(ctf_kb.jsonl)`（本次快照即此做法）。
- 长期建议（可选，P2）：`validateIndexMeta` 的 KB 校验可改为比较 `entry_doc_hashes`/doc-text 哈希，避免仅改 v2 字段就触发 fail-closed；当前 `scripts/fingerprint/build_index.py --reuse-index` 已支持这种增量场景。

## 测试

```sh
cd dsh-plugins/baton-layers
node --test test/fingerprint_trap_suggest.test.ts test/fingerprint.test.ts test/fingerprint_auto.test.ts
```

结果：**31 pass / 0 fail**（新增 12 + 原 fingerprint 13 + auto 6）。另跑 `node --test test/plugin.test.ts`：**6 pass / 0 fail**。

新增测试覆盖：
- 领域/症状/不支持补检索场景映射（web/pwn/reverse/crypto/misc/forensics；`strings 找不到 flag`、`fuzz 扫不到 … 软404`、`padding oracle`、`伪加密`、`zsteg`、`UPX`、`工具说没有` 等）。
- 证据/症状检测、`mergeTrapQuery` 有界且症状在前、`collectMaterialEvidence` 内容分享开关、`selectTrapCandidates` 过滤/去重/排除主候选/上限 3、超时与 trapConfig 边界。
- 本地关键词：证据查询主排序不变 + `trap_candidates` 卡片字段 + `trap_query`；症状查询不补；主候选已有 trap 不补；主 `no_match` 仍可补 trap；`matchMaterial` 保留 `material_version_id`。
- `local_model` / `embedding`（mock 嵌入服务）：证据查询仅多 1 次调用、第二次请求含症状查询+证据线索、主候选逐字段一致、`external_calls`/`usage.calls` 记账正确；症状查询与“主候选已 trap”不发起第二次调用；私有标记在二次查询中同样经 share policy 脱敏为 `[REDACTED_PRIVATE]`。
- 主检索 HTTP 500 / 超时 → 只发主调用、不补检索、无未处理异常；补检索 500 / 挂起（`trap_timeout_ms=80`）→ 主结果、`error`、`external_calls`、`usage` 均不受影响。
- `trap_supplement: false` 恢复旧单调用形态，不输出新字段。
- per-call `{ trapSupplement: false }`：`matchText` 与 `matchMaterial` 均只发主请求（mock 计数 1 次/调用）、主候选与关闭补检索一致、不输出 `trap_query`/`trap_candidates`；显式 `{ trapSupplement: true }` 仍只多 1 次调用；配置级 `trap_supplement=false` 时传 `true` 仍不补。

## 集成注意事项（需 lead 决策/收尾）

1. **工具描述/guidance**：按约束未改 `src/index.ts`、`src/guidance.ts`。建议在 `baton_fingerprint_match` 描述与 guidance 补一句：“证据型查询若主候选未含 trap 卡，会额外返回 `trap_candidates`（仅 `tech_kind=trap`）与可复用的 `trap_query`；主 `candidates` 排序不变，优先交叉核对 trap 卡。”
2. **auto fingerprint（`auto.ts` / `src/index.ts:257`）**：lead 已把 auto 的 `match` 改为 `matchText(digest, defaultSharePolicy(), { trapSupplement: false })`；2257 下实测 `tick` 仅 1 次 8090 请求、`external_calls=1`，不再翻倍（单次约 2.2s，低于 `DEFAULT_PEEK_TIMEOUT_MS=4000`）。`AutoPeekResult`/`fromSnapshot` 仍只透传 `candidates`，不会带 `trap_candidates`/`trap_query`（auto 用 false 时本就不产生）；若希望 `baton_fingerprint_peek` 展示 trap 卡，需在 `auto.ts` 透传这两个字段并另开补检索。
3. **配置落盘**：`trap_supplement` / `trap_timeout_ms` 目前只是 `FingerprintConfig` 可选字段，`config.ts`（task-1 范围）未解析；默认开启/8s。若要 TOML 可配，请在 `config.ts` 解析 `[fingerprint]` 的这两个键。
4. **embedding 模式**：沿用现有实现，每次调用会带全部 KB 文档（当前 2257 条 > 8090 单请求 512 上限，主调用本身即会 400）；`local_model` 不受影响。补检索未引入新的架构性开销（仍为 1 次查询）。
5. 本次复验未重启 DSH（DSH 于 14:08 由 lead 重启，已加载当前插件代码，auto 单次调用实测生效）；未 commit、未调用 qwen4(8080)、未改 KB/索引/其它 src 文件；仅写本报告与 `/tmp/trap2257` 只读快照。
