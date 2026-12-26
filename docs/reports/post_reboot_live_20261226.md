# 重启后 live 复验记录（2026-12-26 14:03–14:45）

> 背景：14:03 左右电脑再次重启；14:03 DSH(3080) 与 8090 嵌入服务自动恢复；qwen4(8080) 未自启，14:09 由 lead 手动拉起；14:14 发现 GPU 显存 7182/8192 MiB（余 672 MiB），按用户要求将 qwen4 从 **256K context → 32K context** 重启，并把 WP 旧卡补全从 batch 4 / max_tokens 2500 降为 **batch 2 / max_tokens 1200**（14:15 起）。本报告记录重启后真实 DSH 路径的 live 验证；不包含真实 flag/密钥。

## 1. 环境状态

| 项 | 值 |
|---|---|
| DSH | 3080 监听（14:03 机器重启；最新 pid 4045，14:44 恢复；加载新插件代码与 `tools.toml`） |
| 嵌入服务 | 8090 监听（最新 pid 4128，14:44 恢复；`/health` 正常） |
| qwen4 | 8080；14:09 首次拉起（256K），14:15 按显存要求改为 **32K context** 重启（`/tmp/run-strata-32k.sh`，pid 28106；engine 约 17.8 GB RSS） |
| KB/索引 | 2257 条 / 2257×1024；WP 161/161 已导入；旧卡补全完成：tech 163/163、WP 272/272（6 张失败重试补齐）；pitfalls/neg 非空 623 条 |
| 显存 | 256K 时 7182/8192 MiB（余 672）；32K + 低 token 预算后约 7.3 GiB（余 ~540 MiB）；补全结束后 **停止 qwen4**，最终 GPU 约 **485 MiB 用 / 7369 MiB 空闲**（14:54 复验） |

## 2. 已验证通过的 live 项

### 2.1 工具层 `baton_tools_list`
- **48 tools** = 9 builtin + **39 custom/local**；`warnings=[]`。
- `pcap_triage` 出现且 `available:true`，command 指向 `~/.dsh/config/baton-layers/wrappers/pcap-triage`，prompt_usage 明确 mode 必填与只读/有界说明。
- 4 个 Web fuzz 工具（ffuf/gobuster/dirsearch/feroxbuster）的 `prompt_usage` 已带 `extra_args` 白名单示例（ffuf 用 `-e`、gobuster 用 `--exclude-length`、dirsearch `-e`、ferox `-x`）。

### 2.2 只读 pcap 分诊（`baton_tool_run` → `pcap_triage`）
- 合成 2 包 pcap（DNS query + HTTP GET）→ `mode=overview`：**ok=true，exit_code=0，73ms**；输出正确给出协议占比（tcp 1/udp 1）、两条会话（`10.0.0.1:40000 ↔ 10.0.0.3:80`、`10.0.0.1:53000 ↔ 10.0.0.2:53`）、DNS 查询 `example.com`、HTTP GET `/flag` Host `x`、`reached=none`。
- 不存在的文件 `/tmp/p1-smoke.pcap`（重启后 /tmp 清理）→ **ok=false，exit_code=2**，stderr 中文 `文件不存在`，并返回 2 条 hints（非零≠无结果 + pcap 先 overview/检查 stderr/上限）。
- 只读/不写盘/不联网由单测与脚本实现保证；本次 live 运行前后 pcap 文件未改。

### 2.3 `extra_args` 白名单与数字字段
- `strings` 传 **数字** `min_len: 4` → **ok=true**，渲染 `'/usr/bin/strings' -n '4' ...`，exit 0；证明 CTF2 P1-2 的“数字被拒”已修复（无需再写 `"4"`）。
- `ffuf` 传 `extra_args:["-x",".zip"]` → **在命令执行前被拒**：`input.extra_args 第 1 项：工具 ffuf 不支持 flag "-x"（白名单：-ac、-e <值>、-fs <值>、-fl <值>、-fw <值>、-fc <值>）`；`command=""`，未启动 ffuf。白名单/语义（ffuf `-x` 是代理，扩展名用 `-e`）生效。

### 2.4 对话层 `baton_dialogue_ask`（CTF2 P0-1 修复后 live）
- 提问“1+1 等于几？只回复一个数字。”：**status=ok**，suggestions=[`2`]；organizer `qwen4-local` 14.55s，reasoning `gpt-6.3-astra` 10.84s，总 25.4s；`cost_usd=0`，两步均 ok。
- 这与 10:40 CTF2 实测的 reasoning 403/超时形成对照：本地 `[dialogue].base_url` 已修为 `/v1`，代码侧 `normalizeDialogueBaseUrl` + 安装器 preflight（HTTP 200）均已生效；**当前 live 已恢复正常**。
- 注意：organizer 用本地 qwen4（约 14.5s），若显存/并发紧张可考虑把 organizer 换成更小模型或关闭 reasoning 阶段；本轮未改配置。

## 3. 指纹层 live 复验（meta 同步后，无需再次重启 DSH）

- **meta 同步**：旧卡补全结束（tech 163/163、WP 272/272；失败 6 张经重试全部补齐）后，执行 `~/Tools/Model/fp-venv/bin/python scripts/fingerprint/build_index.py --reuse-index`：`all document hashes unchanged; no model encode needed`、`reused=2257 encoded=0`、`writes 2257 entries`（0.0s），`kb_sha256` 更新为 `e6ab561678ebada515be2bfab5c7f2055c6545efba13fd4bc0767387520d56e8`；`index_sha256` 仍 `e8915954dc6968a197fac6be7a60506955bae9ba4bacb11a0e1019729f59b1cc`。`refresh_artifacts --write` 后 `errors=0 / flag_pattern_hits=0`。
- **`baton_fingerprint_status`**：**ok=true**，`state=legacy_file`，`entries=2257`，`kb_sha256=e6ab5616…`，`loaded_at=2026-12-26T06:35:02Z`（重启后无需再重启，服务按 KB/meta 变化重载）。
- **`baton_fingerprint_match` 证据查询**（`level0 checksec No RELRO No PIE callsystem vulnerable_function read 溢出 覆盖返回地址`）：
  - 主 `candidates` top1 **`tech:pwn-ret2text` 0.6476**（v2 字段完整），top2 `wp:2024-DownUnderCTF-yawa-8fc3eb8f` 0.5651，top3 `tech:pwn-ret2libc` 0.5437；
  - 额外 `trap_candidates`：**`tech:trap-pwn-triage` 0.6053**（仅 trap，v2 字段完整）；`trap_query="checksec ldd 静态链接 误导 seccomp gdb 失败 工具说没有"`；`external_calls=2`、`usage.calls=2`、632ms（8090 缓存命中）；
  - 主排序与 `trap_supplement=false` 一致（p1-retrieval 只读快照复验；见 `trap_retrieval_20261226.md`）。
- **症状查询**（`fuzz 扫不到 www.zip 备份 软404 二进制 200`）：主 top1 **`tech:trap-web-backup-source-recon` 0.6648**、top3 `tech:playbook-web-recon-to-rce` 0.4792；`external_calls=1`（未重复补检索）；288ms；`trap_query` 仍返回，可复用。
- **`baton_fingerprint_peek`**：`source=fresh`、`stale=false`、`age_ms=1`、`status=ok`、1 个主候选；digest 已剥离 `<system-reminder>`/URL/env，auto 单次主检索（p1-retrieval：2257 下 tick 仅 1 次 8090 请求、`external_calls=1`、无 trap 字段；peek 命中缓存 0 额外请求）。
- 以上均为重启后真实 DSH 路径调用结果（DSH pid 3334 / 8090 pid 3549），不是离线 mock。

## 4. 本轮重启影响与限制

- 重启发生在旧卡补全中途：checkpoint `scrape/enrich_v2_checkpoint.jsonl` 完整保留；qwen4 续跑从 235 → 继续；WP 161/161 与 tech 156/160 已落盘；4 张 tech 失败（JSON 解析）与少量 WP fallback 在结束后用低 token 单卡/小批重试。
- 重启后 qwen4 256K 配置会让显存接近上限（余 ~0.6 GiB）；已按用户要求降至 32K context + 低输出预算（batch 2/1200，后为速度微调 batch 3/1500），并计划补全结束即停止 qwen4，避免再次 OOM。
- 14:03 DSH 重启后加载的是当前工作区插件代码（P1 修复已生效）；最终 KB/meta 同步后无需再次重启即可验证指纹层（若状态缓存未刷新，再重启一次即可）。
