# P1 检索：证据 → 症状 trap 补检索验证（2026-12-26）

任务：task-2（写范围 `src/types.ts`、`src/fingerprint/index.ts`、新增 `src/fingerprint/trap_suggest.ts`、新增 `test/fingerprint_trap_suggest.test.ts`；本报告为额外允许新增的单个文件）。
验证对象：当前 2124 条 KB（`data/knowledge/ctf_kb.jsonl`）+ 预计算索引（`data/knowledge/embeddings.jsonl`）+ 本机 8090 嵌入服务，只读调用。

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

## 集成验证（2124 KB / 8090）

用生产同款加载方式（`loadAppConfig` → `ModelRouter` → `FingerprintService`，配置即 `~/.dsh/config/baton-layers/config.toml`：`local_model`、`min_score=0.35`、`max_candidates=3`、`fusion=false`），对比默认开启与 `trap_supplement: false` 两次只读调用。所有查询主 `candidates` 与关闭补检索时 **完全一致**（JSON 相等）。

| 查询 | 主 top1（分数） | `trap_candidates` | `trap_query` | external_calls 开/关 |
| --- | --- | --- | --- | --- |
| `level0 checksec No RELRO No PIE callsystem vulnerable_function` | `tech:pwn-ret2text` (0.513) | `tech:trap-pwn-triage` (0.624) | `checksec ldd 静态链接 误导 seccomp gdb 失败 工具说没有` | 2 / 1 |
| `Dangerous RSA n e=3 c` | `tech:crypto-rsa-wiener` (0.472) | `tech:trap-crypto-oracle-encoding` (0.642) | `RSA 小指数 共模 填充 oracle 没反应 编码 nonce 复用 随机数 工具没有结果 格 LLL` | 2 / 1 |
| `voip pcap` | `wp:2025-qwbs9-quals-6.0-8f13bfd7` (0.474) | `tech:trap-forensics-hidden-data` (0.592)、`tech:trap-misc-stego-encoding` (0.373) | `pcap 非标准端口 zip 伪加密 隐藏数据 文件尾部` | 2 / 1 |
| `strings 找不到 flag` | `tech:trap-reverse-extraction` (0.382) | （未补检索；主候选已含 trap，`trap_candidates` 缺省） | `strings 找不到 flag UTF-16 UPX 反汇编不对 覆盖层` | 1 / 1 |
| `ThinkPHP 6.0.0RC4 /www.zip` | `tech:php-deser-thinkphp` (0.469) | `tech:trap-web-backup-source-recon` (0.635)、`tech:trap-false-negative-checklist` (0.408) | `fuzz 扫不到 备份 www.zip 软404 二进制 200` | 2 / 1 |
| `pcap 流量 voip`（补充） | `wp:2025-qwbs9-quals-6.0-8f13bfd7` (0.499) | `tech:trap-forensics-hidden-data` (0.608)、`tech:trap-misc-stego-encoding` (0.375) | 同 forensics | 2 / 1 |
| `n=123 e=3 c=456`（补充） | `tech:crypto-rsa-common-attacks` (0.408) | `tech:trap-crypto-oracle-encoding` (0.638) | 同 crypto | 2 / 1 |
| `fuzz 扫不到 www.zip 备份 软404`（症状） | `tech:trap-web-backup-source-recon` (0.635) | （未补检索，避免重复） | 同 web | 1 / 1 |
| `pad 图片 隐写 zsteg 没有结果`（症状） | `tech:trap-misc-stego-encoding` (0.526) | （未补检索） | 同 misc | 1 / 1 |
| `matchMaterial`：`level0`（elf；probe.notes 含 checksec/callsystem） | `tech:pwn-ret2libc` (0.537) | `tech:trap-pwn-triage` (0.557)，保留 `material_version_id=mat-integration-1` | 同 pwn | 2 / 1 |

说明：8090 有查询 LRU 缓存，上表 `duration_ms` 不具代表性（首查冷启动约 6s，命中缓存约 20–30ms）；额外调用以 `external_calls` 2/1 为准。所有 `trap_candidates` 均通过 `min_score=0.35` 过滤、带完整卡片字段（`when`/`steps`/`commands`/`trap_tags` 等）、`tech_kind === 'trap'`，最多 3 条。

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
2. **auto fingerprint（`auto.ts`）**：未在写范围，未改。auto 已可按 lead 计划改为调用 `matchText(digest, policy, { trapSupplement: false })`，恢复单次嵌入调用（8090 实测单次约 2.2s），避免超过 `DEFAULT_PEEK_TIMEOUT_MS=4000`；但 `AutoPeekResult`/`fromSnapshot` 目前只透传 `candidates`，仍会丢掉 `trap_candidates`/`trap_query`（若希望 `baton_fingerprint_peek` 也展示 trap 卡，需在 `auto.ts` 透传这两个字段；auto 本身若用 false 则不会产生它们）。
3. **配置落盘**：`trap_supplement` / `trap_timeout_ms` 目前只是 `FingerprintConfig` 可选字段，`config.ts`（task-1 范围）未解析；默认开启/8s。若要 TOML 可配，请在 `config.ts` 解析 `[fingerprint]` 的这两个键。
4. **embedding 模式**：沿用现有实现，每次调用会带全部 KB 文档（当前 2124 条 > 8090 单请求 512 上限，主调用本身即会 400）；`local_model` 不受影响。补检索未引入新的架构性开销（仍为 1 次查询）。
5. 未重启 DSH、未 commit、未调用 qwen4、未改 KB/索引/其它 src 文件；运行中的 DSH 仍是旧内存模块（插件目录为符号链接，重启/重载后生效）。
