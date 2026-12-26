# CTF2 实测报告：Baton 层在真实练习场题目上的表现

**时间**：2026-12-26 10:40–10:48（Asia/Shanghai，11:35 截止内）｜**分支**：`feat/dsh-baton-layers`｜**写入范围**：仅本报告；未改代码/KB/其他 tracked 文件；未输出、记录或提交任何真实 flag；未调用 submit；目标 host 与附件签名 URL 均脱敏。

## 一、环境与 KB 状态

- DSH 重启后新插件；`baton_fingerprint_status`：backend `local-model:baton-ctf-qwen3-embedding-0.6b`、`legacy_file`、2076 条、sha256 `c1e4bd55…`、loaded_at 10:40:08、external_share_allowed=false；7 张 `tech:trap-*` 均在库（web、false-negative、reverse、pwn、crypto、forensics、misc）。
- `ctf2_agent_whoami`：Agent `Baton`，147/176 solved，max_environments=1，active_environments=0；未用 competition/submit。
- 环境：单环境串行，共 3 次启动（iamthinking×2、BackupFile×1），start→`access_ready` 约 7–21s；每次用后立即 `ctf2_user_delete_practice_id_challenges__256757641d37`，返回 `removed:true`。4 个附件题直接下载（5 分钟签名 URL 均及时下载，不贴 URL），不占环境；无启动失败/排队。
- 调用量：`baton_tools_list` 1（47 工具/31 CLI）；`baton_tool_run` 20（17 次 `ok:true`；3 次 `ok:false`：strings 参数校验、gobuster 软404 exit1、zsteg exit1）；`baton_fingerprint_match` 9（全 ok，1.9–2.6s）；`baton_search` 1（ok，507ms）；`baton_fingerprint_peek` 2；`baton_dialogue_ask` 1。

## 二、逐题实测表（bug 编号见第三节）

| 题目（方向） | 环境/附件 | Baton 检索（查询要点 → top1/候选分） | v2 / 陷阱卡 | 工具、退出码与 hints | 耗时 |
|---|---|---|---|---|---|
| `[安洵杯2019]iamthinking`（Web） | 环境×2（均销毁）；`/www.zip` 900,796B PK → ThinkPHP `VERSION='6.0.0RC4'`、PHP/7.2.25、`Index::index` 对 `$_GET['payload']` `unserialize`、`preg_match('/^O/i')`；`/` 403、`/public/` 200、随机路径 404/310B | 源码/版本证据 → **top1 `tech:php-deser-thinkphp` 0.5291**；top2 `wakeup-bypass` 0.5142、top3 `serializable-custom` 0.5141。`baton_search`（ThinkPHP 6.0.0RC4 Pivot withAttr POP 链）→ 6 条，top1 `ax1sX/SecurityList`（Pivot/withAttr 源码）、#3 Mochazz TP6 链、#4 安洵杯 Pivot 分析 | top1 为 legacy gadget：有 `when/steps/verify/commands/highlights`，**缺 `pitfalls/negative_result_checks/trap_tags/evidence_wp`**，`steps` 仅重复 summary；trap 卡未入 top3（改症状查询后 `trap-web` top1 0.8014 全字段） | ffuf：`www` → exit0 空 + 1 hint（P1-3）；`www,www.zip` → 仅 `www.zip` 200；bash `ffuf -e .zip` 命中；`baton_tool_run file` exit0 8ms | 启动→ready≈7/21s（2 次）；指纹 2.48s；搜索 0.51s；约 4min |
| `[ACTF2020]BackupFile`（Web） | 环境（销毁）；**软 404**：随机路径/`www.zip` 等均 200/28B 同页；`/index.php.bak` 200/347B 源码（`is_numeric` 弱比较）；`/flag.php` 200/0B（未读） | 症状查询（软404/备份扫不到/二进制200）→ **top1 `tech:trap-web-backup-source-recon` 0.8014**；top2 `trap-false-negative-checklist` 0.4936 | 全 v2：`when/steps(6)/verify/pitfalls(5)/negative_result_checks(5)/commands(3)/trap_tags(6)/evidence_wp/difficulty/review_status=reviewed` | ffuf 默认 11/11 全 200（软404噪声；仅 `.bak` 347B）；gobuster 默认 exit1 + stderr 软404 + 2 hints（P1-3）；ferox 自动滤 28B → `.bak` 347B、`flag.php` 0B，exit0；dirsearch 自动校准同结果 2.2s | 约 4min |
| `jarvisoj_level0`（Pwn） | 附件 `level0` 7,200B（ELF64，sha256 `1196beed…`），未起环境；checksec No RELRO/No canary/NX/No PIE/not stripped；readelf `callsystem@0x400596`、`vulnerable_function@0x4005a6`、`read/system` 导入；ROPgadget 100 gadgets（`pop rdi;ret@0x400663`） | 保护/符号/字符串证据 → **top1 `tech:pwn-ret2libc` 0.6469**；top2 `ctf-pwn/rop-and-shellcode` 0.5952；**`tech:trap-pwn-triage` 仅 #3 0.5896**；KB 无 `tech:pwn-ret2text` | trap-pwn #3 全 v2（reviewed）；top1 legacy 仅 steps/verify/commands/highlights | checksec exit0 370ms（stderr 有 `_curses` terminfo 噪音）；readelf 75ms；ROPgadget 253ms；file 6ms；`strings min_len=5` 报错 / `"5"` 成功（P1-2） | 指纹 2.56s；约 3min |
| `[GXYCTF2019]luck_guy`（Reverse） | 附件 `attachment.zip` 3,527B → ELF64 9,176B not stripped；strings 见 `get_flag`、提示语及 flag 前缀片段（不复述），未解 | 证据查询 → **top1 `tech:trap-reverse-extraction` 0.5831**；top2 单字节 XOR 还原 WP 0.5315 | trap-reverse 全 v2（reviewed，steps 6/pitfalls 5/negative checks 5/trap_tags 7） | `ida_headless info` exit0 2.23s（36 函数；`get_flag/patch_me/main`）；strings exit0 7ms | 指纹 1.88s；约 2min |
| `Dangerous RSA`（Crypto） | 附件 zip 1,046B → `problem` 793B；`n` 2047-bit、`e=3`、`c` 909-bit；python 验证 `c = m³` 精确（m 303-bit，未还原明文） | 证据查询 → **top1 `tech:crypto-rsa-common-attacks` 0.4703**（含小指数/立方根）；`trap-crypto` 未入 top3；症状查询（oracle/编码/nonce）→ **top1 `trap-crypto-oracle-encoding` 0.6784** | 证据 top1 legacy（steps 重复 summary、无 pitfalls 等）；trap-crypto 全 v2（reviewed，steps 6/pitfalls 5/negative checks 4/trap_tags 6） | python 复算；`sage`、`RsaCtfTool` 均存在（未调用）；未用 baton 工具 | 指纹 2.46s；约 2min |
| `snake`（Misc） | 附件 zip 274,859B → `snake.jpg` 278,654B（600×378）；EOI `0x43ef2` 后附加 394B，`PK` 魔数；binwalk：ZIP file count 2, 394B | 证据查询 → **top1 `tech:trap-misc-stego-encoding` 0.6753**；top2 `tech:misc-jpeg-exif-stego` 0.5818 | trap-misc 全 v2（reviewed，steps 6/pitfalls 5/negative checks 5/trap_tags 6） | **zsteg exit1**（Ruby `NoMethodError … ZPNG::JPEG::SOF0`，P2-3），stderr 却给 `394 bytes of extra data after image end … 0x43ef4`；hint 仅通用非零退出；binwalk exit0 11ms 确认 ZIP；exiftool exit0 123ms | 指纹 1.96s；约 3min |
| `voip`（Forensics） | 附件 zip 168,530B → `voip.pcap` 533,122B；scapy 2.8.0：2302 包（UDP 2294），主端口 5066↔14728，SIP 5060；**tshark/tcpdump/capinfos 均缺，Baton 工具无 pcap 解析器** | 证据查询 → **top1 `wp:2025-qwbs9…`（RTP/G.711 μ-law 提取+ASR+八进制 DP）0.5541**；top2 `ctf-forensics/network.md` 0.5248；`trap-forensics` 未入 top3；症状查询 → **top1 `trap-forensics-hidden-data` 0.7126** | 证据 top1 为 WP（legacy）；trap-forensics 全 v2（reviewed，steps 6/pitfalls 5/negative checks 5/trap_tags 6） | 无 pcap 工具 → python scapy 统计；binwalk/exiftool 可用；未导出音频 | 指纹 1.94s；约 2min |

## 三、发现的问题、精确复现与建议（按 P0/P1/P2）

### P0（对话层不可用）
- **P0-1 `baton_dialogue_ask` 推理环节 HTTP 403**：以 Pwn 分诊问题+level0 证据调用 → `status:error`、`suggestions:[]`；`organizer`（qwen4-35b）ok 18.73s，`reasoning`（gpt-6.3-astra）9.68s 报 `HTTP 403（鉴权失败或 API key 无效）`，总 28.4s。与前序会话 401 一致，重启后未恢复。**建议**：核对 reasoning API key/baseURL；失败时在状态中标记对话层不可用，并保留 organizer 结果（当前未返回）。

### P1（影响可用性/正确性）
- **P1-1 `baton_fingerprint_peek` 预热超时 + 缓存/摘要污染**：连续 2 次调用均 `source:"stale", stale:true, error:"auto fingerprint timeout after 1500ms"`（age 24.2s / 8.5s）；digest 含 `<system-reminder> Time sampled…`、完整 env JSON（含 `access_url`）和原始命令输出；返回候选与当前题无关（SSRF writeup；HART-IP/ICS）。**建议**：提高预热超时或缓存上次成功匹配；digest 剥离 system-reminder/URL/原始输出并脱敏；当前匹配失败时不要把旧候选当当前结果。
- **P1-2 `strings` 的 `min_len` 传数字被拒**：`baton_tool_run {name:"strings", input:{filename:"…/level0", min_len:5}}` → `ok:false, error:"input.min_len 必须是非空字符串"`；改 `"5"` → `ok:true, exit_code:0`。根因 `src/tools.ts:171-176` 要求所有占位符为 string，`buildCustomToolInputSchema` 统一 `type:"string"`，而 `tools.toml:441` prompt_usage 写 `min_len=最小字符串长度，常用 4`。**建议**：对数字/布尔做归一化，或 prompt_usage 明示 `"4"`，错误信息说明期望类型。
- **P1-3 Web 扫描模板无法传推荐过滤参数**：hints 要求软404 用 `-ac`/`--exclude-length`、备份用 `-e .zip`，但模板固定 `ffuf -w {wordlist} -u {url}`、`gobuster dir -u {url} -w {wordlist}`。实测 BackupFile 需 bash `--exclude-length 28` 才继续；ThinkPHP `www` 无结果，需 bash `-e .zip` 或显式含扩展名字典。**建议**：增加受控 `extra_args` 或内置 `-ac`/`--exclude-length`/`-e` 字段。
- **P1-4 取证缺 pcap 工具**：`baton_tools_list` 无 tshark/tcpdump/pcap 工具，本机三者均缺；voip 只能 python scapy。**建议**：新增 `tshark` 或受控 scapy pcap 分诊工具（会话/端口统计、流导出）。
- **P1-5 Pwn 检索偏差 / 缺 ret2text 卡**：level0 明显是 `callsystem` 直接 ret2text，top1 却是 `pwn-ret2libc` 0.6469，`trap-pwn-triage` 仅 #3 0.5896；KB 无 `ret2text` tech 卡（仅 3 处文本提及）。**建议**：补 `tech:pwn-ret2text`，或在 ret2libc 卡加“先查 win/callsystem 符号”分支，并给 trap-pwn 增加“存在 callsystem/win 符号”指纹。

### P2（体验/覆盖优化）
- **P2-1 legacy 卡 v2 字段稀疏**：`tech:php-deser-thinkphp`、`pwn-ret2libc`、`crypto-rsa-common-attacks` 及多张 WP 的 `steps` 仅重复 summary，无 `pitfalls/negative_result_checks/trap_tags/evidence_wp`；trap 卡则完整。**建议**：给高频 tech 卡补 pitfalls/负结果检查，或候选标注“v2 不完整”。
- **P2-2 trap 卡依赖症状措辞**：原始证据查询（level0 保护/符号、voip pcap、Dangerous RSA 数值）中相关 trap 卡均未入 top3；加入“无结果/软404/缺工具/非标准端口”等症状词后立刻 top1（0.68–0.80）。设计使然，但 Agent 需先写症状；建议支持“证据→症状”自动改写或提示。
- **P2-3 `zsteg` 在 JPEG 上崩溃**（0.2.14，`ZPNG::JPEG::SOF0#alpha_used?`），stderr 首行却已给出 `394 bytes of extra data`；`binwalk` 可正交确认。**建议**：包装层识别该 stderr 给专用 hint，或升级/固定 zsteg，文档标注 JPEG 用 binwalk/xxd。
- **P2-4 `checksec` stderr 噪音**：每次输出 `Warning: _curses.error: setupterm…`（exit 0、结果正确）干扰判读；建议工具环境设 `TERM=xterm`。
- **P2-5 摘要含目标 URL**：peek digest 出现完整 `access_url`（首次）；虽为本地模型，建议脱敏。
- **P2-6 指纹耗时**：9 次 match 共约 20s（单次 1.9–2.6s），可用但可加短缓存/并行。

## 四、跨方向总结：哪些层有用 / 无用

- **很有用**：`fingerprint_match`（top1 在 6/6 方向主题相关，Pwn 选型偏差见 P1-5；7/7 trap 卡可按症状检出且 v2 全；ThinkPHP→gadget 卡、BackupFile→trap-web 0.80、luck_guy→trap-reverse、snake→trap-misc、voip→RTP WP 均直接给出方向）；`baton_search`（507ms、6 条高相关；ThinkPHP Pivot/withAttr 链与安洵杯分析直接命中，与前序会话结论一致）；`baton_tool_run`+hints（4 次触发：ffuf 空结果、gobuster 软404 exit1、zsteg exit1，提示准确；file/checksec/readelf/ROPgadget/strings/ida_headless/binwalk/exiftool 均正常，IDA 无头 2.2s 可用）。
- **部分有用**：trap 卡（需症状措辞；原始证据 top1 常是 technique/WP）；Web 扫描工具（能扫，但推荐参数需 bash 回退）；`peek` 当前实现无信息增益（超时+污染+不相关）；`dialogue`（organizer 可用、reasoning 403，最终不可用）。
- **无用/缺口**：无 pcap 解析工具；对话层不可用；无 ret2text 卡。
- **流程**：环境启动快（7–21s）、销毁即时、单并发满足；5 分钟附件 URL 足够；所有环境已销毁，未发现遗留。

## 五、未完成项与原因

- 未解/未提交任何题（按要求仅层实测、不提交；BackupFile 已 solved；iamthinking 仅确认源码/链方向，未构造 payload/读 flag）。
- 未测 `baton_dialogue_ask` 成功路径（P0-1）；未测 `remote_probe`/`read_evidence`（本会话未暴露对应 `baton_*` 工具，属内置/工作流侧）；未测 competition 流程（无需）。
- 未对 voip 做 RTP 提取/ASR（tshark 缺失且非解题目标）；未对 Dangerous RSA 输出明文、未完成 luck_guy 反编译（避免 flag 痕迹/控制时间）。
- 未重测 NewStar 备份题与 ret2text 题（已由 BackupFile/ThinkPHP/level0 覆盖同类层）；未做完整字典爆破（小字典足以验证层行为）；未测 `baton_kb_resolve_reference`（无历史引用需求）。

## 六、实测后修复（11:05–11:30，待 DSH 重启后生效）

| 问题 | 处理 | 验证 |
|---|---|---|
| P1-1 / P2-5 `peek` 超时 + digest 污染（system-reminder/env/access_url/原始命令） | `src/index.ts` 新增 `digestSafeText`：剥离 `<system-reminder>`、URL（含 access_url）、env/token/凭据与 braced flag 形态，再进 goal/observation/hypothesis；`DEFAULT_PEEK_TIMEOUT_MS` 1500→4000ms（本地嵌入实测 1.9–2.6s）；guidance/工具描述同步 ≤4s | `fingerprint_auto.test.ts` 通过；需重启后用 `baton_fingerprint_peek` 复测 `source`/`digest` 与无关候选 |
| P1-2 `strings min_len=5` 数字被拒 | `tools.ts` 在输入校验与模板渲染中接受有限数字/布尔并转字符串；错误信息说明期望类型；新增单测 | `tools.test.ts` 5/5 通过（`msg:5` → `'5'`） |
| P1-3 扫描模板无法传 `-ac/--exclude-length/-e .zip` | hints 增加“若当前模板无法追加…改用 bash 并保留原始输出”；模板受控 `extra_args` 仍列为 P1 优化 | `tools.test.ts` hints 断言通过 |
| P2-4 checksec `_curses` stderr 噪音 | 工具干净环境增加 `TERM=xterm` | `tools.test.ts` 断言 `TERM=xterm` 通过 |
| P2-1 / P1-5 高频 legacy 卡字段稀疏 + 缺 ret2text | 新增 `tech:pwn-ret2text`（`docs/reports/cards/followup_ret2text_20261226.jsonl`，reviewed，含 symptoms/pitfalls/负结果）并给 `tech:trap-pwn-triage` 增加 callsystem/win/ret2text 症状指纹；已用 `enrich_card_v2.py` 补 `tech:php-deser-thinkphp`、`tech:pwn-ret2libc`、`tech:crypto-rsa-common-attacks` 的 when/steps/verify/pitfalls/negative_result_checks/trap_tags（检查点 3/3 ok） | KB 校验 + `refresh_artifacts --check`；候选字段以重启后 live 为准 |
| P0-1 `baton_dialogue_ask` reasoning 403/超时 | **根因已定位并修本地配置（11:35）**：`~/.dsh/config/baton-layers/config.toml` 的 `[dialogue].base_url` 为 `https://www.aivalux.com`，插件请求 `/chat/completions` 被 403/超时；改为 `https://www.aivalux.com/v1`（备份 `config.toml.bak-*`，权限 600）后实测 `/v1/chat/completions` **HTTP 200**。需重启 DSH 生效；建议插件对 dialogue base_url 自动补 `/v1` 或安装器 preflight 校验 | 直接端点探测 200；重启后 `baton_dialogue_ask` 复测（本报告快照为修复前） |
| P1-4 无 pcap 工具 | **未新增**：本机缺 tshark/tcpdump/capinfos；建议后续在 tools catalog 加受控 `tshark`（会话/端口统计/流导出）或 scapy 只读分诊脚本，并加对应 trap hint | 记录为 P1 后续 |
| P2-2 trap 卡需症状措辞 | 设计使然（trap 卡 fingerprint 即症状）；后续可在检索层做“证据→症状”自动改写或候选附带 trap 查询建议 | 记录为 P2 后续 |

> 说明：本报告第二至五节是 10:40–10:48 的 live 快照（2076 条 KB）；14:03 重启后已完成最终 live 复验（第八节），下文“尚未重启/需重启”均为历史表述；11:35 另修复了本地 `[dialogue].base_url` 缺 `/v1`（详见第六节 P0-1），该配置不在 release 资产内、重启 DSH 生效；之后新增 28 张 WP、P0/playbook、ret2text 与 3 张旧卡补全，最终条数与哈希见 `docs/releases/` 与 `kb_stats.json`。最终 live 复测需重启 DSH 加载最新插件/KB（安装器 `--check-only` 与 `scripts/eval/run_trap_eval.py` 可离线验证）。

## 七、P1 轮次修复与复验（12:10–12:30）

> 第六节是 11:05–11:30 的修复记录；以下为收到“继续 P0/P1/P2”后的第二轮实现，已覆盖第六节中列为“未修/待优化”的项。

| 原问题 | 第二轮实现 | 验证 |
|---|---|---|
| P1-3 扫描模板无法传过滤参数 | `baton_tool_run` 新增受控 `input.extra_args`（仅 ffuf/gobuster/dirsearch/feroxbuster；白名单 flag + 值格式；拒绝未知 flag、位置参数、shell 元字符/空白/引号/反引号/管道/重定向；schema 可选 array，max 24 项/128 字符/400 总长）。**ffuf 用 `-e`（`-x` 是代理，不进白名单），gobuster 用 `--exclude-length/-x`，dirsearch 用 `-e/-f/--exclude-status`，ferox 用 `-x/-B/-C`**。hints/prompt_usage/工具描述同步 | `test/extra_args.test.ts` 9 pass；真实 ToolManager 渲染 ffuf `["-ac","-e",".zip,.bak"]` 通过；ffuf `-x`、checksec `extra_args` 被拒；全量 129 pass |
| P1-4 无 pcap 工具 | 新增只读 `scripts/tools/pcap_triage.py`（755 行；classic pcap 纯 Python + pcapng/scapy 回退；overview/conversations/streams/dns/http/strings；不写盘/不联网/不执行内容；`--max-packets/--max-seconds/--top/--max-output-bytes` 有界；tshark 缺失可用）。catalog + `configure_tools.py` script 条目 → wrapper `wrappers/pcap-triage`；本机 tools.toml 39 工具（备份 `tools.toml.bak-p1-20261226-120130`） | `test/pcap_triage.test.ts` 12 pass；合成 6 包 DNS/HTTP/SIP/字符串 pcap 各 mode 通过；`python3 -S` 无 scapy classic 通过；只读/mtime/目录不变；空/截断/坏 magic exit 2 |
| P0-1 dialogue 403/超时 | 代码侧 `normalizeDialogueBaseUrl`：根路径/无路径自动补 `/v1`，`/v1`、`/api` 保持不变；`normalizeChatUrl(..., 'legacy_dialogue')` 同步；`routerFromDialogueConfig` 应用。安装器增加 dialogue preflight（`GET <normalized>/models`，5s，不打印 key/响应体；200 OK，401/403/超时 WARN 不阻断；`--skip-dialogue-preflight` 可跳过） | `dialogue.test.ts` 新增 mock 黑盒通过；`--check-only --profile web --skip-tests` 实测 `OK dialogue preflight: GET https://www.aivalux.com/v1/models -> HTTP 200`，全部自动校验通过 |
| P2-2 trap 卡依赖症状措辞 | 新增 `trap_suggest.ts` + `FingerprintResult.trap_candidates/trap_query`：主检索后**至多一次**独立补检索（仅证据型查询、主候选无 trap、无显性症状时）；只把 `tech_kind=trap` 放入 `trap_candidates`（top 3），主 `candidates` 排序逐字段不变；`trap_query` 可复用；失败/超时吞掉不影响主结果；配置 `trap_supplement`/`trap_timeout_ms`（默认开/8s）与 per-call `{trapSupplement:false}`；auto fingerprint 用 per-call false（避免二次调用超出 peek 预算；peek 仍只返回主候选） | `test/fingerprint_trap_suggest.test.ts` 12 pass；集成（2124 KB/8090）：`level0 checksec…` → 主 top1 `tech:pwn-ret2text` 0.513 + `trap_candidates` `tech:trap-pwn-triage` 0.624；`Dangerous RSA n e=3 c` → `trap-crypto-oracle-encoding` 0.642；`voip pcap` → `trap-forensics-hidden-data` 0.592；`ThinkPHP 6.0.0RC4 /www.zip` → `trap-web-backup-source-recon` 0.635；症状查询不重复调用；`external_calls` 2/1 如实记账 |
| P2-1 旧卡 v2 字段稀疏 | 第二轮对旧 190 tech / 300 wp 中缺字段的卡运行 `enrich_card_v2.py`（`--only-missing --no-think --batch-size 4`；no-think 经本机实测输出质量可用、速度快 3–5 倍）；先 tech 后 wp；最终填充数以 `kb_stats.json` 为准 | 8 张 tech 试跑输出（pitfalls/neg 各 3 条，含具体寄存器/工具坑点）人工抽查通过；全量结果见后续 `kb_stats.json` 与 `p1_improvements_20261226.md` |
| P2-4 checksec TERM / P2-5 digest URL | 已完成（TERM=xterm；digest 脱敏 system-reminder/URL/env/flag 形态；peek 4s） | 单测 + 全量 129 pass |

补充：
- `baton_fingerprint_match` 描述与 guidance 已说明 `trap_candidates`（仅 trap）与 `trap_query`、`extra_args` 白名单、`pcap_triage` 用法。
- `baton_fingerprint_peek` 不触发 trap 补检索、仅主候选；需要 trap 卡/症状建议时调 `baton_fingerprint_match`（已在描述/guidance 标注）。
- 安装器 `--check-only` 复验（2124 KB，12:25）：KB/index/meta 一致、38→39 local tools、8090 健康、指纹 smoke、Trap 卡+v2、Trap replay 7/7、dialogue preflight 200 全部通过。
- 历史说明：12:25 时尚未重启 DSH；**14:03 重启后已于 14:35–14:45 完成最终 live 复验（见第八节）**。
## 八、最终 KB 与重启后 live 复验

- 最终 KB **2257 条**（7 Trap + 161 WP + 19 P0/playbook + 1 ret2text；旧 tech 163/163、旧 WP 272/272 pitfalls/negative 补全）；`kb_sha256` `e6ab561678ebada515be2bfab5c7f2055c6545efba13fd4bc0767387520d56e8`，`index_sha256` `e8915954dc6968a197fac6be7a60506955bae9ba4bacb11a0e1019729f59b1cc`。
- 14:03 重启后 live 复验（详见 `post_reboot_live_20261226.md`）：`baton_fingerprint_status` entries=2257；证据查询 `baton_fingerprint_match` 返回 `trap_candidates`（trap-pwn 0.6053）且主 top1 `tech:pwn-ret2text`；症状查询 top1 trap-web 0.6648、external_calls 1；`baton_tool_run` pcap_triage/extra_args/数字 min_len；`baton_dialogue_ask` status=ok（organizer 14.5s + reasoning 10.8s，P0-1 已恢复）。
- 10:40–10:48 的 live 快照为 2076 条；P1 轮次 129 tests、installer `--check-only`、直接 Node 集成与 old_eval 均针对新代码；最终 live 复验已在 14:35–14:45 完成（无需再次重启 DSH）。
