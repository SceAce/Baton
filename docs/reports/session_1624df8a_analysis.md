# DASCTF 2026 冬季赛会话 `session-1624df8a` 分析

分析对象：`~/.dsh/sessions/--home-sceace-Tmp-DesCtf--/` 下本会话树，共 **15 个 session**
（ROOT `session-1624df8a…` + 14 个 teammate 子会话）。
比赛：DASCTF 2026 冬季赛 · AI Agent 赛道，19:00–21:00。
最终结果：**Agent 榜第 4 名 / 314，3041 分，16/17 题**（唯一未解：14行诗）。

## 一、各层使用程度

全树工具调用 2126 次，其中 Baton 相关 **93 次（4.37%）**；**14/15 个 session** 至少用过一层
（仅 `poem14-helper` 为 0）；ROOT 自己只用 3 次（tools_list / status / search），
90/93 次来自 teammate。

| 层 / 工具 | 调用数 | 使用 Agent 数 | 占 Baton 调用 | 耗时 | 状态 |
|---|---:|---:|---:|---:|---|
| 工具层 `baton_tool_run` | 55 | 5 | 59.1% | 总 29.9s，平均 544ms | 54/55 成功（1 次 IDA decompile 失败） |
| 搜索层 `baton_search` | 20 | 11 | 21.5% | 总 8.7s，平均 433ms | 20/20 status=ok |
| 指纹层 `baton_fingerprint_match` | 11 | 9 | 11.8% | 总 13.2s，平均 1.20s | 10 ok + 1 no_match |
| 工具发现 `baton_tools_list` | 5 | 5 | 5.4% | — | 47 个工具 |
| 指纹状态 `baton_fingerprint_status` | 1 | 1（ROOT） | 1.1% | — | entries 2041 |
| 对话层 `baton_dialogue_ask` | 1 | 1（web-easy2） | 1.1% | **64.0s** | ok，7 条建议 |
| 自动缓存 `baton_fingerprint_peek` | 0 | 0 | 0% | — | 未被调用 |
| `baton_kb_resolve_reference` | 0 | 0 | 0% | — | 未被调用 |

补充：观察层不是工具调用；`observer/sessions/*/candidates.json` 为本会话树共写入
**400 条候选 / 271 个不同值**。

### 按 session 的使用分布

| Agent | 总工具 | Baton | 占比 | Baton 明细 |
|---|---:|---:|---:|---|
| ROOT | 558 | 3 | 0.5% | tools_list 1，status 1，search 1 |
| reverse-easy | 96 | 12 | 12.5% | tools_list 1，tool_run 9（IDA），search 2 |
| pwn-easy | 85 | 24 | 28.2% | tools_list 1，fingerprint 1，tool_run 22（IDA） |
| go-gate | 76 | 7 | 9.2% | tools_list 1，fingerprint 1，tool_run 5（IDA 4 + seccomp-tools 1） |
| spy-swan | 78 | 5 | 6.4% | tools_list 1，tool_run 2（binwalk），fingerprint 1，search 1 |
| pwn-easy2 | 193 | 17 | 8.8% | tool_run 17（IDA） |
| web-easy | 74 | 3 | 4.1% | search 2，fingerprint 1 |
| web-easy2 | 190 | 3 | 1.6% | search 1，fingerprint 1，dialogue 1 |
| misc-easy | 109 | 8 | 7.3% | fingerprint 2，search 6 |
| cipherneuron | 58 | 3 | 5.2% | fingerprint 2，search 1 |
| crypto | 50 | 2 | 4.0% | search 2 |
| crypto2 | 90 | 3 | 3.3% | fingerprint 1，search 2 |
| spy-swan2 | 122 | 2 | 1.6% | fingerprint 1，search 1 |
| poem14 | 319 | 1 | 0.3% | search 1 |
| poem14-helper | 28 | 0 | 0% | — |

## 二、各层效果

### 1. 工具层：使用集中，但 ROI 最高

- 55 次调用里：`ida_headless` 52 次（51 成 1 败，平均约 0.57s）、`binwalk` 2 次、`seccomp-tools` 1 次。
- 5 个使用 `baton_tool_run` 的 teammate 中，**4 个所属任务最终出 flag**：
  - `reverse-easy`：19:04:47–19:05:12 连续 9 次 IDA 分析 EasyVEH.exe；19:05:40 给出 EasyVEH flag，19:06:15 给出 tea-cup flag；两题均 accepted（19:05:43、19:06:17）。
  - `go-gate`：19:05:00–19:05:19 用 IDA 反编 main.main/traced/rc4crypt，19:05:44 给出 go-gate flag；19:06:15 再用 seccomp-tools 查 silent-orw，19:09:57 给出 silent-orw flag。两题 accepted。
  - `pwn-easy`：19:07:04–19:07:27 22 次 IDA 反编 canteen；19:09:27 报 tcache-canteen flag，19:09:29 accepted。
  - `pwn-easy2`：19:48:25–19:51:00 17 次 IDA 反编堆题；最终 heapheap accepted（20:32:40）。
  - `spy-swan`：2 次 binwalk 未直接产出 flag；该题后来由 `spy-swan2` 用 bash 解出。
- 5 个工具层用户都先调用了 `baton_tools_list`，工具发现路径正常。
- 结论：工具层是本场**最明确有效**的层，尤其 IDA 无头反编在 RE/PWN 上直接缩短了定位时间（9 次调用 → 2 题、4 次 → 2 题、22 次 → 1 题）。

### 2. 搜索层：广度大、命中稀，但有一个决定性命中

- 20 次 / 11 个 Agent，全部 status=ok，返回 5–6 条结果。绝大多数推理结论是 “No useful results / not helpful”。
- **明确有用 1 次**：`misc-easy` 19:06:35 用精确题面中文
  `"小明遇到了一道难题" "图片" "看不出端倪" CTF Water MISC`
  搜到 NSSCTF《[鹏城杯 2022] Misc_water》题解，得出“倒置 JPG + FFT 盲水印 + width-height stego”路线；
  19:08:07 报 Water flag，19:08:09 accepted。距搜索约 90 秒。
- 带赛事名/年份的 query（ROOT 的 `DASCTF 2026 冬季赛…`、crypto/crypto2 的 `DASCTF CKKS…`）基本返回无关网页；
  query 越贴近题面独特中文/专有名词，越可能命中同型旧题。
- 结论：搜索层成本低（平均 0.43s）但命中率约 1/20；作为“旧题同型题解”入口很有价值，需改 query 生成策略。

### 3. 指纹层：平均延迟低、但 top1 稳定性差，且新 82 张卡几乎没发挥作用

- 11 次调用，10 次有结果、1 次 no_match（`web-easy` 的 AuditPlex），平均 1.20s，最长 4.75s（spy-swan）。
- 明确被采用：
  - `misc-easy` 19:05:50：Water 的 top1 `wp:energyCTF2025-black_white` 给出“双图二值化异或隐写”思路，推理中明确称 “very relevant candidate”，随后着手比较图片差异。
  - `spy-swan` 19:06:11：top2 `pcap 自定义协议载荷偏移爆破 + gzip 流重组` 触发“偏移爆破/数据被插删”思路；虽然该 session 未解出，但方向被后续接手者继续。
  - `cipherneuron` 第二次：看到 `ctf-ai-ml/model-attacks.md`，但表示目前只有 excerpt、未继续取文档。
- 明确无效/被忽略：`web-easy`（no_match）、`spy-swan2`（“No direct hit”）、`web-easy2`（“Fingerprint didn't help much”）、`cipherneuron` 第一次（“not very relevant”）；其余未在推理中被引用。
- **新 82 张 `tech:*` 卡在 11 次查询的 top1 中一次都没出现**；top3 里只出现 3 次：
  `tech:rev-anti-debug`（go-gate）、`tech:crypto-lattice-lll`（crypto2）、`tech:misc-audio-stego`（cipherneuron 第二次，且不相关）。
  本场指纹 top 命中仍以老 `wp:*` / `ctfskill:*` / `ctfwiki:*` 为主。
- 原因猜测：query 直接带题名/赛事名（如 `CipherNeuron`、`AuditPlex`、`A_Spy_Swan_Song`、`CKKS`），
  向量更接近已有题解/技能文档；通用技法卡语义距离远。
- 结论：指纹层作为“同族旧题提示”可用，但 top1 噪声大；对本场 16 题的实际直接贡献目前只能确认 Water 1 题（外加 spy-swan 的方向提示）。

### 4. 对话层：仅 1 次，64 秒，零贡献

- `web-easy2` 20:10:44 发起，20:11:48 返回（64.0s；organizer 31.4s + reasoning 32.7s）。
- 返回 7 条“证据分级/不要把未命中当安全证明”等保守建议；没有给出隐藏路由或 KDF 构造答案。
- 调用后的下一段推理直接转向“准备 enum 脚本 + 等新环境 URL”，没有引用对话建议。
- 结论：当前配置下对话层**成本最高、收益最低**；只适合在长时间卡死且需要证据梳理时使用，不适合赛时高频求助。

### 5. 观察层（Observer）：高召回、高噪声，漏了 1 个带引号 flag

- 15 个 session 共写入 **400 条候选 / 271 个唯一值**；其中 `DASCTF{...}` 形态 91 条 / 35 个唯一值。
- 对 16 个 accepted flag 的覆盖：**15/16（93.8%）被捕获**，且 15 个都在提交前已出现（提前 1–90 秒）。
- **漏报**：`DASCTF{[redacted-easyveh-flag]}`。原因是 `observer.ts` 的 `isCodeConstruct` 把其中
  `'` 当作代码特征过滤；`CANDIDATE_RE` 本身能匹配。这是可以直接修的 bug。
- 精度低：271 个唯一值里仅 15 个真 flag（约 5.5%）；35 个 `DASCTF{}` 唯一值里 15 个真 flag（约 43%）。
  其余是 CSS/JS/JSON 花括号、`flag{...}`/`DASCTF{...}` 占位符、错误猜测（如 heapheap 旧环境 flag、`DASCTF{jordan…}`）。
- 候选来源以 `bash`（827 条来源引用）、`web_search`（380）、`baton_search`（332）、`write`（126）为主，代码/日志噪声大。
- 观察层没有自动提交；且在 agent 日志里未看到“因 Observer 提醒才提交”的直接证据（flag 多由 teammate message 送达）。它的价值主要是人工兜底。

### 6. 自动缓存 / 其它

- `baton_fingerprint_peek` **0 次调用**；`baton_kb_resolve_reference` 0 次。
- 说明自动预热缓存虽已上线，但在本场没有被 solver 消费（也没有 guidance 明确提示使用）。是否后台 tick 正常工作，单从 session 事件无法验证。
- `baton_fingerprint_status` 是 ROOT 在开赛前做健康检查（entries 2041）。

## 三、总体判断

1. **真正的价值集中在工具层**：5 个 teammate 用 IDA/binwalk/seccomp，按时间线直接对应 6 个解题（RE/PWN 全部涉及）。这类“本地确定性工具”比检索/建议更可靠。
2. **搜索层与指纹层是低概率高回报**：1 次搜索命中同型题直接送 Water；指纹的 1 次“双图异或”提示也指向 Water。但 20 次搜索里 19 次无效、11 次指纹里大部分未被使用，且 82 张新卡 top1 贡献为 0。
3. **对话层和自动 peek 目前使用率/收益都太低**：一个 64s 安全化长回答被忽略；peek 没被调用。应降低默认曝光或改提示/模型。
4. **观察层召回高（15/16）但精度低（5.5% 按唯一值）**，需要修引号漏报、去噪和跨 session 合并；作为人工兜底有价值，但不能替代提交前确认。

## 四、建议（按优先级）

1. **保持并强调工具层**：`baton_tools_list` → `baton_tool_run` 的路径有效，尤其 IDA 无头；把 RE/PWN 场景的引导写得更直接。
2. **搜索 query 去掉赛事名/年份**，优先用题面独特中文短语、附件名、题目专名；加外部搜索结果引用/命中要点。
3. **指纹层做“题名过滤/通用卡降权”**：对带强专名的 query 不做泛化卡召回或降低 overview 权重；新 82 张卡更适合做兜底，而不是抢 top1。
4. **对话层**：当前 64s/1 次的模式不适合塞进解题主循环；若要保留，给“只输出可执行技术假设/验证命令”的专用 prompt 并设超时上限；否则只在卡死 ≥5 分钟时用。
5. **Observer 修复**：允许 flag 内的 `'`（至少对 `DASCTF{` 等已知前缀），并优化噪声（占位符、CSS、错误候选去重/降权），跨 session 合并同值。
6. **自动 peek**：要么在 prompt/guidance 里明确告诉 solver “可先 peek 当前指纹快照”，要么暂缓作为主路径；当前零使用。
