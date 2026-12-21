# Baton V1

面向 CTF 参赛者的**本地**协作 Agent：提交题目目标与附件，Workflow 负责决策，Worker 在独立副本上执行明确任务，Observer 独立展示进度与候选 Flag，所有候选由人确认，**不自动提交 Flag**。

> 设计图与早期构想见文末“原始构想”；V1 的当前实现、运行方式与验收记录以本文件及 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md) 为准。

![Baton-v1设计图](./doc/img/Baton-v1.png)

## V1 已实现范围

| 模块 | 实现位置 | 状态 |
|---|---|---|
| **Workflow** | `src/workflow/` | Mock 规划器（M1 离线演示）；OpenAI 兼容 `chat/completions` 真实规划器；严格 JSON 计划校验；每轮独立会话上下文；外部内容不可信声明与二次脱敏 |
| **工具层 ToolsManager** | `src/tools/`、`src/tools_api.rs` | 单一动态注册表：内置 6 工具（text_analysis/inspect/shell/search/fingerprint/dialogue）+ 本地/远程 CLI 安全工具（local/remote、`path` + `args_template` `{field}`、timeout/tags/sudo）+ SSH 主机/密码/私钥口令/sudo 凭据（askpass 临时文件、stdin 传 sudo、只写不回显）+ 本地 stdio / HTTP / SSE / SSH stdio MCP 发现与调用 + 批量导入导出与 AI 采集提示词；Prompt 目录、Workflow 计划校验、Executor 执行前校验/执行、`/api/tools` 与 WebUI 工具层共享实时目录，CRUD 后热更新 |
| **Executor** | `src/executor/`、`src/snapshots/` | 文本统计、inspect、shell（独立副本、进程组终止、超时/取消、输出上限）、search、fingerprint、dialogue；等待缺件报告；快照先写文件再发布索引、恢复与校验 |
| **Observer** | `src/observer/` | 扫描报告/日志/结构化候选；合并同值来源；事件重放幂等；候选只提醒与待确认，不自动提交 |
| **Probe** | `src/probe/` | 按扩展名与魔数探测文本/ELF/归档/PDF/图片等属性；未知字段保留为未知；题目交互信息 |
| **Fingerprint** | `src/fingerprint/` | `local` 关键词、`embedding` 远程嵌入、`local_model` 本地 0.6B 模型 + 预计算向量索引三种后端；无匹配/未配置/超时/错误分别报告；只发送允许分享且脱敏文本 |
| **Search** | `src/search/` | DeepSeek `/tools/search`、SearXNG、Tavily、Brave、DuckDuckGo 适配器；摘要 + 原始链接；来源合并；无结果/未配置/超时/错误区分；仅真实 HTTP 计外部调用与费用 |
| **Dialogue** | `src/dialogue/` | 小模型整理可分享背景 → 推理模型建议（各自可走不同 provider/池）；分步保留失败环节与 usage；建议及 evidence_refs 保留在报告中，不直接改写事实或创建任务 |
| **本机服务与 WebUI** | `src/http.rs`、`web/` | Axum HTTP/SSE + 纯 HTML/CSS/JS 单页控制台；题目工作台采用固定视口布局：中央人机交互（最新结论/追问输入）+ 右侧常驻候选 Flag 与页签式检查器（任务/报告/指纹/认知/运行/事件），机器细节、报告与日志默认折叠按模块展开，异常任务置顶；状态优先加载；SSE 可续传；事件历史过期自动重载；候选通知去重；冲突与共同出处展示 |
| **持久化** | `src/store.rs` | SQLite（bundled）保存状态、任务/尝试/报告/候选/事件/幂等键/快照索引；事务提交后再派发；重启恢复 |

关键行为：

- **原件只读、副本运行**：材料原件按 sha256 存入 `blobs/`，每次 attempt 使用独立工作区与快照；恢复沿用 `task_id`、生成新 `attempt_id`，旧报告只供追溯，迟到报告不会覆盖新结果。
- **大附件与流式上传**：默认不限制附件大小（`max_upload_bytes = 0`；显式正数仍可限制并返回 413 `payload_too_large`）。HTTP multipart 逐块流式写入 `data_dir/upload-tmp/`（不把整文件读入内存），随后流式计算 SHA-256 并原子写入 `blobs/`，成功/失败均清理临时文件；小文件（≤32MiB）走完整 Probe，大文件走有界前缀探测（标记未全文解析）。支持常见虚拟机扩展 `vmdk/vdi/vhd/vhdx/qcow/qcow2/ova/ovf/vbox/vmsd/vmsn` 等。工作区复制/哈希校验为流式；初始指纹与决策摘录只读取 blob 有界前缀。任务工作区超过快照 512MiB 上限时跳过快照并保留任务报告/结果（日志与 unknown 中说明，无法从该次运行恢复）。
- **一致性与恢复**：同一题目同一时刻只提交一轮决策；状态、任务、已处理报告编号在同一事务提交；模型无效答复不改变上次有效状态；重启将未结束尝试标为 `interrupted`。
- **人工控制**：暂停不启动新任务但接收在途报告；停止取消排队并终止运行中任务；等待、预算/时间上限、明确重试与重做均显式记录。
- **数据保护**：附件、网页、日志、模型回复按不可信文本展示；私有标记、候选样式文本、常见密钥格式在**所有外发内容**中脱敏；原始未授权附件正文不会发送给外部模型/搜索/embedding 服务。
- **候选不自动提交**：Observer 发现候选只生成待确认提醒；确认/排除由人决定；示例/占位候选同样需要人工判断。
- **冲突与来源**：相反的结构化报告结论（如 `answer=left` 与 `answer=right`）并列保留双方依据、任务、报告与适用材料版本，标记 `pending`；同一 URL/知识来源按规范 URL 聚合，独立证据只按模块种类计数，重复转述不重复计数，也不会自动升级为事实。
- **单实例保护**：同一数据目录使用 `flock` 独占锁，第二个进程启动会被拒绝，避免两个协调器同时决策同一题目。
- **决策上下文与用量闭环**：每轮上下文附带只读参考段（有上限的指纹摘要、冲突视图、来源/共同出处摘要，均脱敏且不自动成为事实）；`usage_json` 合并 Workflow 与任务 token 用量，Dialogue/Search(DeepSeek)/Embedding/Exploration 的估算费用累计到 `cost_spent_usd`，达 `max_cost_usd` 后不再发起新的外部调用；`exploration` 角色（默认 low 池）用于搜索查询为空/占位时的低成本 query 生成（Mock 模式不调用）。
- **报告自动指纹回流**：Executor 返回的每份有效报告（`report` 指纹）都会自动形成指纹记录，经当前指纹后端（local / embedding / local_model）脱敏后匹配本地知识库，写入指纹库并在下一轮作为只读指纹摘要进入主决策上下文；按 `attempt_id` 去重、跳过指纹任务报告、遵守费用上限。服务启动后会在后台为活跃题目的历史报告补齐缺失的报告指纹（不阻塞启动、可重复执行）。
- **决策上下文压缩与报告合批**：上下文中新报告有界截断，历史报告/任务最新报告/历史结论仅保留紧凑摘要，避免重复喂入整份日志；Workflow 提示词要求精炼事实、合并独立探测、减少无目的轮次。仅因报告触发下一轮且同题仍有运行中兄弟任务时，最多等待 `report_batch_wait_ms`（默认 3000ms，`0` 关闭）合并报告后再请求模型；用户消息、明确重试、控制操作与新材料不等待。冲突识别会跳过 HTTP 响应头块，避免把 `content-length`/`date` 等误判为结论冲突。
- **模型池对冲与故障切换**：多成员 chat 模型池默认启用错峰并发对冲（`model_hedge_delay_ms` 默认 8000ms）：首成员启动后若在延迟内未返回有效响应，则并发启动下一成员；任意已启动成员失败会立即启动下一成员；第一个有效响应胜出并中止其余仍在途的请求。全部失败时返回最后一次失败原因，`attempts` 记录每项尝试（含被取消的对冲请求）。设 `0` 恢复严格串行故障切换；对冲会在模型较慢时产生额外并发请求（注意上游计费），并将被取消尝试标记为“并发对冲未胜出，已取消”。
- **模型失败自动重试（最多 5 次）**：决策模型失败（`model_invalid`、`model_timeout`、`model_error`）时不再立刻停下等人工，而是保持 `running` 自动重试，最多 **5 次自动重试**（首次 + 5 次 = 最多 6 次失败尝试）。每次失败仍记录 failed `decision_runs`/usage 与 `round_failed`，并追加 `model_retry` 事件（`attempt` 1..5、`max_retries` 5）；待处理报告/消息保持未处理，下一轮重新读取。重试耗尽后才进入 `waiting_user`，消息明确“已自动重试 5 次仍失败…请明确重试”。`unconfigured` 不自动重试；上游明确因 max_tokens 截断（`finish_reason=length`）且自动提升到 65536 仍失败时也直接进入 `waiting_user` 并给出截断诊断，不再盲目重试 5 次；暂停/停止不触发重试；成功提交、用户显式重试/重启/恢复、追问、目标更正、补交材料、任务重试/快照恢复会重置预算。计数持久化在 `problems.model_retry_count`（启动时自动迁移旧库），重启后保留。
- **多候选 Flag 并存**：不同取值的候选按 `normalized_value + 材料版本` 独立建行（各自 `candidate_detected`、独立确认/排除），已有一个 pending/confirmed/excluded 候选不会阻止后续不同候选出现/提醒/展示；相同值重复出现仅合并来源（`candidate_updated`）。Observer 仅提醒候选，人工确认/排除，不自动提交。

## 快速开始

要求：Rust 1.100+（edition 2021）。SQLite 使用 `rusqlite` bundled 编译，无需系统 SQLite；TLS 使用 rustls。首次构建需要能获取 Cargo 依赖。

```sh
# 1) M1 离线演示（Mock 主模型 + 临时数据目录；不访问网络）
cargo run -- --demo

# 2) 启动离线 Mock 服务（真实 HTTP/SSE/WebUI/执行器；数据保存在 ./baton-data）
cargo run -- --mock --bind 127.0.0.1:8787 --data-dir ./baton-data
# 浏览器打开 http://127.0.0.1:8787/

# 3) 工程检查
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`--demo` 会启动真实 Axum 服务与执行器，上传 `alpha\nbeta\nalpha\n`，断言：

- 2 个并发任务分别得到 3 行、alpha 2 次、beta 1 次；
- 追问“不同内容的数量是多少？”回答 `不同内容的数量是 2。`，任务数仍为 2；
- 暂停后重复回放同一候选事件只提醒一次；
- 首页、完整状态、原始材料与快照保留，刷新后仍为暂停状态。

不带 `--mock` 时，程序从 TOML 配置文件 / 环境变量加载真实配置；**主模型未配置时不会静默回退到 Mock**，而是保持未配置并在界面/等待原因中明确显示。此时仍可启动服务、创建题目和查看状态，需要模型的轮次会等待/失败并保留已有记录。

`--acceptance` 运行 M1 演示并指向自动化验收套件；M2 与 EC 用例以 `cargo test` 和 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md) 为准。

## TOML 配置、供应商与模型池

推荐使用 TOML 配置（也可以用 WebUI 顶部的“模型与配置”编辑）：

- 默认主配置文件：`~/.config/baton/config.toml`；可用 `--config <path>` 或 `BATON_CONFIG` 指定。
- **工具层独立配置**：工具定义与 MCP 在 `~/.config/baton/tools.toml`（可用 `BATON_TOOLS_CONFIG` 覆盖）；SSH 主机与 sudo 凭据在 `~/.config/baton/ssh_hosts.toml`（可用 `BATON_SSH_HOSTS_CONFIG` 覆盖）。两者与主配置同目录、由 API 原子写入并强制 `0600`；旧主配置中的 `[tool_settings]` / `[custom_tools]` 不再生效（加载时忽略，下次保存主配置时移除）。详见 [`docs/TOOLS.md`](docs/TOOLS.md)。
- 示例与字段说明：[`baton.example.toml`](baton.example.toml)、[`tools.example.toml`](tools.example.toml)、[`ssh_hosts.example.toml`](ssh_hosts.example.toml)。仓库不包含真实密钥；建议配置文件权限 `0600`。
- 优先级：CLI（`--bind`/`--data-dir`/`--mock`/`--config`）> `BATON_*` 环境变量 > TOML > 默认值。
- 结构：`[providers.*]` 定义 OpenAI 兼容端点；`[models.*]` 把上游模型绑定到 provider；`[pools.high|daily|low]` 定义有序故障切换模型池；`[roles]` 把角色映射到池或单个模型；`[search]`、`[fingerprint]` 配置搜索与指纹。
- 默认角色建议：`workflow_main = "daily"`（主决策日常池）、`exploration = "low"`（探索与低成本辅助调用）、`dialogue_organizer = "low"`、`dialogue_reasoning = "high"`、`embedding` 指向独立嵌入模型。
- 池内成员按顺序尝试；连接失败、超时、408/429/5xx 或无效响应会故障切换到下一个成员，全部失败才返回错误，且真实模式绝不静默切换到 Mock。
- `api_key` 可直接写在本地 `0600` 配置文件中，或用 `api_key_env = "ENV_NAME"` 引用环境变量；API/WebUI 永不回显密钥，WebUI 中 Key 只写不改。
- **模型生成参数**（`[models.*]`，可在 WebUI「模型与配置 → 供应商和模型 → 模型编辑 → 生成参数」直接调整，模型列表与默认模型页显示生效摘要/预设）：
  - `context_length`（上下文长度，tokens，可选）：Baton 侧上下文预算。配置后 Workflow 主模型会按池成员中最小的 `context_length`、预扣 `max_tokens` 输出空间后，对发往模型的报告/事实/指纹等上下文做确定性压缩并保持合法 JSON（保守按约 1 字符≈1 token 估算）；该字段不发送给上游。留空保持原有行为。
  - `max_tokens`（输出 token 上限，可选）：作为 OpenAI 兼容 `max_tokens` 发送；推理模型的思考 token 通常也计入该上限，设置过低可能导致 `content` 为空或 JSON 被截断，建议按模型能力设为 16384/32768/65536 或留空。当上游返回 `finish_reason=length`（明确被 max_tokens 截断）时，路由器会自动将本成员 `max_tokens` 提升到至少 4×（最低 16384、上限 65536，最多 2 次）并按比例放宽本次请求超时（上限 300s）重试同一成员，不把确定性截断当成“不是合法 JSON/空响应”反复消耗自动重试；显式 `ChatOptions.max_tokens` 覆盖（如配置测试 1024）不自动提升。
  - `reasoning_effort`（思考强度，可选）：支持 `none | minimal | low | medium | high`（`off` 等同 `none`，`auto/default/空` 不发送）；非空时作为 OpenAI 兼容顶层字段 `reasoning_effort` 发送，上游不支持该参数时请保持默认。强度越高通常越慢、思考 token 越多。
- **模型配置方案（多份保存 + 快速切换）**：在“模型与配置”弹窗顶部的“模型方案”栏可以保存当前草稿为方案（名称+说明，可覆盖同名方案）、下拉选择后一键“切换应用”、删除方案。每份方案保存一套 `providers / models / pools / roles` 模型目录（含本地密钥，供切换后恢复），单独存放在主配置同目录的 `model_profiles.toml`（默认 `~/.config/baton/model_profiles.toml`，可用 `BATON_MODEL_PROFILES_CONFIG` 覆盖）；文件原子写入并强制 `0600`，API 永不回显密钥（`GET` 仅返回名称/描述/数量/角色/是否当前生效等脱敏 metadata）；`active` 由后端将方案目录与当前生效配置比较得出。应用方案会写回 `config.toml`（保留 limits/search/fingerprint/server 等非模型配置）并热更新模型路由/服务；保存或覆盖方案本身不会修改当前配置。
- 配置 API：`GET /api/config` 返回脱敏配置，`PUT /api/config` 校验并原子写入 TOML（随后热更新模型路由/搜索/指纹配置），`POST /api/config/test` 测试 provider/model/pool/role/search/fingerprint 连通性，`POST /api/config/provider-models` 按供应商配置拉取上游模型列表（供 WebUI 选择添加，不落盘/不回显密钥）。
- 旧的纯 `BATON_*` 环境变量配置继续兼容（见下节），不提供 TOML 时按旧方式工作。

## 工具层（ToolsManager）

工具层让 Workflow 能像调用内置工具一样调用专业安全工具，而不必在每轮对话里重新解释工具用法。完整字段、示例、导入格式与安全边界见 [`docs/TOOLS.md`](docs/TOOLS.md)。

- **工具类型与标识**：`source` 为 `builtin` / `cli` / `mcp`；`scope` 为 `local` / `remote`（MCP 的 stdio 为 local，http/sse/ssh_stdio 为 remote；网络属性 `network` 区分 local/external）。MCP 工具名固定为 `mcp__<server_id>__<tool_name>`。
- **CLI 工具**：`tools.toml [cli_tools.<name>]` 定义 `title`、`description`、`scope`、`path`、`args_template`、可选 `prompt_usage`、`timeout_secs`（1–600，默认 60）、`requires_materials`、`use_sudo`、`ssh_host`（remote 必填）、`enabled`、`tags`。`args_template` 用 `{field}` 声明输入占位符（字段名 `[A-Za-z_][A-Za-z0-9_]*`，禁用 `_tool`、空/嵌套花括号）；运行时逐值做 POSIX shell 单引号转义，`path` 同样转义。Python 脚本可写 `path = "/usr/bin/python3"`、`args_template = "/path/script.py {arg}"`。
- **SSH 远程 CLI 与 sudo**：`ssh_hosts.toml` 保存主机（`auth = "password" | "key"`、密码/私钥路径/口令、`workdir`（默认 `/tmp/baton-work`）、`strict_host_key_checking`、`enabled`）及本机 sudo 密码。登录密码/私钥口令经临时 askpass 脚本（`0700`，退出删除）传递给 `ssh`，不出现在命令行；sudo 密码经 stdin 传给 `sudo -S`（远程优先 `sudo_password`，缺省回退登录密码；本地使用 `[local].sudo_password`）。远程命令在 `host.workdir` 执行，**不会自动同步本地附件**。
- **MCP 管理**：`tools.toml [mcp_servers.<id>]` 支持本地 `stdio`（`path`/`args`/`cwd`/`env`）、远程 `http`/`sse`（`url`/`headers`，处理 `Mcp-Session-Id` 与 SSE 响应）与 `ssh_stdio`（`path`/`args`/`ssh_host`/`cwd`）。启动时对启用的 server 做一次短暂发现；每次发现/调用新建进程或连接（无连接池），支持超时、取消与凭据/错误体脱敏。
- **导入 / 导出与 AI 采集**：`GET /api/tools/export` 输出 `baton-tools/v1`（不含任何密码、env/headers 值，仅 `*_keys`）；`POST /api/tools/import` 支持 `dry_run` 预览、`conflict = skip | overwrite | rename`、逐项错误汇总与 Claude Desktop 风格 `mcpServers` 别名；实际导入原子写 `0600` 并触发变更 MCP 的发现。`GET /api/tools/import-prompt`（WebUI“获取提示词/复制提示词”）提供固定格式提示词：粘贴给别的 AI 检查本机/授权远程机器，输出单段 `baton-tools/v1` JSON，再粘贴回 Baton 预览/导入。
- **常见 CTF 工具示例**（仅为示例，路径/参数需用 `which`、`--help` 或 AI 采集确认，不代表已安装）：`checksec`（`/usr/bin/checksec --file={filename} --output={format}`）、`sqlmap`（`/usr/bin/sqlmap -u {url} --batch`）、IDA（如 `/opt/ida/idat64 -A -S{script} {filename}`）、`gdb`（`-q -batch -ex {cmd} {filename}`）、`strings`、`readelf`、`binwalk`、`nmap`（`-sV -Pn -p {ports} {target}`）、`ffuf`、`hashcat`、`python3 /path/script.py {arg}`；配置示例见 `tools.example.toml` 与 `docs/TOOLS.md`。
- **热更新与校验**：Workflow 系统提示中的工具清单、计划校验、Executor 执行前校验/命令渲染/MCP 调用均使用同一共享目录；工具 CRUD、SSH 主机、MCP 服务与禁用列表经 API/WebUI 修改后立即生效并持久化，无需重启。

## 真实服务配置（环境变量 / 旧兼容方式）

配置支持 TOML 文件、WebUI/配置 API 与 `BATON_*` 环境变量；敏感值只保存在本机，不写入仓库。**供应商、模型、模型池、角色（providers/models/pools/roles）以及模型生成参数（max_tokens/context_length/reasoning_effort）通过 TOML 或 WebUI/`/api/config` 管理**，没有旧式 `BATON_*` 环境变量；`BATON_*` 主要用于旧兼容的 workflow/dialogue/search/fingerprint 端点与 limits 覆盖（优先级：CLI > 环境变量 > TOML > 默认值）。示例：

```sh
# Workflow：OpenAI 兼容 chat/completions
export BATON_WORKFLOW_MODE=real
export BATON_WORKFLOW_BASE_URL=https://your-endpoint.example/v1
export BATON_WORKFLOW_MODEL=your-model
export BATON_WORKFLOW_API_KEY=...            # 也可只放在环境里

# Fingerprint：本地知识库（默认）或 embedding / local_model 服务
export BATON_FINGERPRINT_MODE=local          # local | embedding | local_model | unconfigured
# export BATON_FINGERPRINT_MODE=embedding
# export BATON_FINGERPRINT_BASE_URL=https://your-endpoint.example/v1
# export BATON_FINGERPRINT_MODEL=embedding-model
# export BATON_FINGERPRINT_API_KEY=...
# local_model 额外需要预计算索引：BATON_FINGERPRINT_INDEX=data/knowledge/embeddings.jsonl

# Search：deepseek | searxng | tavily | brave | duckduckgo
export BATON_SEARCH_PROVIDER=deepseek
export BATON_SEARCH_BASE_URL=https://api.deepseek.com/v1
export BATON_SEARCH_API_KEY=...              # DeepSeek Search 使用同一把 DeepSeek API Key
# export BATON_SEARCH_COUNT=6
# export BATON_SEARCH_NEED_CONTENT=false
# 兼容示例：export BATON_SEARCH_PROVIDER=searxng; export BATON_SEARCH_BASE_URL=https://searxng.world

# Dialogue：小模型整理背景 + 推理模型建议（OpenAI 兼容）
export BATON_DIALOGUE_BASE_URL=https://your-endpoint.example/v1
export BATON_DIALOGUE_SMALL_MODEL=small-model
export BATON_DIALOGUE_REASONING_MODEL=reasoning-model
export BATON_DIALOGUE_API_KEY=...

# 可选：本地全局私有标记（也可按题目填写）
export BATON_PRIVATE_MARKERS='内部token,个人路径'  # 支持逗号/分号/换行分隔

cargo run -- --bind 127.0.0.1:8787 --data-dir ./baton-data
```

常用配置：

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `BATON_BIND` / `--bind` | `127.0.0.1:8787` | 监听地址 |
| `BATON_CONFIG` / `--config` | `~/.config/baton/config.toml` | 主配置文件路径 |
| `BATON_DATA_DIR` / `--data-dir` | `./baton-data` | 数据目录（SQLite、blobs、工作区、快照） |
| `BATON_WORKFLOW_MODE` | 自动：有 base_url+model 即 real | `real`、`mock`、`unconfigured` |
| `BATON_WORKFLOW_BASE_URL` / `_MODEL` / `_API_KEY` | — | OpenAI 兼容服务；`base_url` 可写到 `/v1` |
| `BATON_WORKFLOW_TIMEOUT_SECS` | `60` | 主模型单次调用超时 |
| `BATON_WORKFLOW_INPUT_COST_PER_1K` / `_OUTPUT_COST_PER_1K` | `0` | 费用估算单价（USD / 1K tokens） |
| `BATON_MOCK_CALL_COST_USD` | `0` | Mock 每次调用模拟费用（用于预算测试/演示） |
| `BATON_FINGERPRINT_MODE` | `local` | `local`、`embedding`、`local_model`、`unconfigured` |
| `BATON_FINGERPRINT_KB` | `data/knowledge.jsonl` | 本地知识库路径 |
| `BATON_FINGERPRINT_INDEX` | — | `local_model` 使用的预计算向量索引 JSONL |
| `BATON_FINGERPRINT_MIN_SCORE` / `_MAX_CANDIDATES` | `0.28` / `3` | 本地匹配阈值与候选数 |
| `BATON_FINGERPRINT_TIMEOUT_SECS` / `_API_KEY_ENV` | `30` / — | 指纹请求超时 / 引用 API Key 的环境变量名 |
| `BATON_SEARCH_PROVIDER` / `_BASE_URL` / `_API_KEY` | 未配置 | 公开搜索；`deepseek` 调 `/tools/search`，`searxng` 需要 `BASE_URL` |
| `BATON_SEARCH_TIMEOUT_SECS` / `_MAX_RESULTS` | `15` / `6` | 搜索超时与结果数；DeepSeek 另支持 `BATON_SEARCH_COUNT`、`BATON_SEARCH_NEED_CONTENT` |
| `BATON_SEARCH_API_KEY_ENV` / `_ORI_QUESTION` / `_LOCALIZATION` | — | 搜索环境变量 Key 名 / DeepSeek 搜索可选参数 |
| `BATON_DIALOGUE_BASE_URL` / `_SMALL_MODEL` / `_REASONING_MODEL` / `_API_KEY` | 未配置 | 对话两阶段模型 |
| `BATON_DIALOGUE_TIMEOUT_SECS` | `60` | 对话模型单次调用超时 |
| `BATON_MAX_WORKERS` | `5` | 全局并发 Worker 上限 |
| `BATON_MAX_UPLOAD_BYTES` | `0`（不限制） | 单次上传总大小上限；`0` 表示不限制，显式正数才启用限制（TOML `[limits] max_upload_bytes` 同理） |
| `BATON_MAX_FILES` | `20` | 单次上传文件数上限 |
| `BATON_MAX_TASKS_PER_ROUND` | `20` | 单轮新任务上限 |
| `BATON_MAX_ROUNDS_PER_PROBLEM` | `200` | 单题决策轮次上限 |
| `BATON_REPORT_BATCH_WAIT_MS` | `3000` | 仅报告触发决策时等待同题兄弟任务报告合批的最长毫秒数；`0` 关闭（TOML `[limits] report_batch_wait_ms`） |
| `BATON_MODEL_HEDGE_DELAY_MS` | `8000` | 模型池错峰并发对冲延迟：当前成员超过该时间未返回则并发启动下一成员，先成功的有效响应生效；`0` 关闭（TOML `[limits] model_hedge_delay_ms`，最大 60000） |
| `BATON_EVENT_RETENTION` | `0`（不裁剪） | 保留的最近事件数；>0 时旧事件过期 |
| `BATON_MAX_COST_USD` / `BATON_MAX_WALL_SECONDS` | 不限 | 新题默认费用/时间预算上限 |
| `BATON_SHELL_TIMEOUT_SECS` | `60` | 单条 shell 任务默认超时 |
| `BATON_OUTPUT_LIMIT_BYTES` | `1048576` | shell 输出捕获上限（超出截断并标注） |
| `BATON_TOOLS_CONFIG` | 主配置同目录 `tools.toml` | 工具层配置路径覆盖（内置禁用列表、CLI 工具、MCP server） |
| `BATON_SSH_HOSTS_CONFIG` | 主配置同目录 `ssh_hosts.toml` | SSH 主机与本机 sudo 凭据路径覆盖 |
| `BATON_MODEL_PROFILES_CONFIG` | 主配置同目录 `model_profiles.toml` | 模型配置方案存储路径覆盖（0600） |
| `BATON_SSH_BIN` | `/usr/bin/ssh`（存在时）否则 `ssh` | SSH 可执行文件覆盖（测试用伪 ssh 注入） |
| `BATON_PRIVATE_MARKERS` | 空 | 额外全局私有标记（逗号/换行分隔） |
| `BATON_MAX_COST_USD` / `BATON_MAX_WALL_SECONDS` | 不限 | 新题默认预算上限（创建时也可按题覆盖） |
| `BATON_LOG` / `RUST_LOG` | `info,baton=info` | 日志过滤；日志不打印请求正文或密钥 |

> 说明：`BATON_SEARCH_PROVIDER=duckduckgo` 使用公开 HTML 端点，可能受网络/反爬影响；生产或稳定验收建议 SearXNG/Tavily/Brave。公开搜索的真实结果取决于外部服务。
>
> 验收时用过的公开 SearXNG 实例：`https://searxng.world`（见 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)）。真实搜索可用内置示例复跑：
>
> ```sh
> BATON_SEARCH_PROVIDER=searxng BATON_SEARCH_BASE_URL=https://searxng.world \
>   cargo run --example search_smoke -- "CTF writeup"
> ```

## 使用方式（WebUI）

1. 打开首页，点击“新建题目”：填写目标、可选附件（多文件，**附件大小默认不限制**，支持 misc/虚拟机大文件；默认每次最多 20 个文件）、私有标记、是否允许附件内容外发、可选费用/时间上限。
2. 题目运行后，页面是固定视口的工作台：顶部紧凑显示标题、状态、控制按钮与关键指标（目标描述默认折叠）；可暂停、继续、明确重试、停止、重新启动、结束本题、更正目标。
3. 中央是**人机交互区**：顶部“关键时间线”记录从开始到各里程碑的相对耗时（`+MM:SS.t`）与本地时间——开始、Observer 疑似 Flag 第 1/2/... 次出现（每个候选一条）、Workflow 验证/结论首次出现（最早候选后首个结论）、人工确认 Flag；当前用时与运行中任务/决策轮次的耗时会每秒实时跳动，不依赖 SSE 或任务完成刷新。最新结论突出展示，历史结论、追问记录、事实/证据默认折叠；追问输入框固定在中央列底部，可补充信息、澄清目标、追问或明确重做/允许重试此前任务。
4. 右侧是**常驻候选 Flag + 检查器**：候选 Flag 面板固定在右侧顶部、实时更新，不随内容滚动被顶走；待确认与已确认 Flag 都直接展示（已排除折叠），日志位置 `log_path:line` 在卡片上直接可见并支持复制，来源/摘录可展开；待确认候选直接可确认/排除。下方页签为 **任务 / 报告 / 指纹 / 认知 / 运行 / 事件**：任务与报告按工具/模块分组并默认折叠，失败/异常任务与错误报告置顶红色高亮；报告只显示缩略摘要，点击才展开完整 known/unknown/日志/快照；指纹展示初始/报告/任务记录，默认折叠候选摘录；材料、全局认知（事实/假设/排除）、冲突、共同出处、运行轮次与事件流均按模块折叠。候选必须人工“确认”或“排除”，确认只影响该候选，不自动提交，也不会自动把题目标为已解决；结束本题需显式选择结果。
5. 页面先加载 `ProblemState` 与事件游标，再订阅 SSE；断线后按 `Last-Event-ID`/`after` 补取，历史不足（410 / `reset`）时重新读取状态与未处理提醒；刷新/重连不会重复派发任务。
6. 两个标签页同时操作时，控制请求携带 `expected_control_version`；过期页面会收到 409 `stale_control_version`，界面提示刷新后重试。
7. 顶部“模型与配置”打开配置面板，顶部“模型方案”栏可保存/切换/删除多份模型配置方案（切换应用前若草稿有修改会确认放弃）；页签为：**供应商和模型 / 默认模型 / 模型池 / 搜索 / 指纹 / 工具层 / 系统**（系统页只读展示限制与服务信息）。供应商和模型页可用预设芯片添加供应商（DeepSeek、OpenAI、OpenRouter、Moonshot、智谱、通义千问、MiniMax、本地 Qwen/llama.cpp、自定义），并在同页为该供应商点击“获取模型列表”从上游自动拉取后勾选/搜索/全选加入本地模型，或“手动添加”/编辑模型；默认模型页直接编辑各角色映射；模型池页可新建、增删成员、调整顺序、补齐默认 `high/daily/low` 池；搜索与指纹页编辑对应配置，搜索与指纹页均可测试连通性（指纹测试会校验本地知识库/本地模型索引或嵌入服务）。模型、角色、池、搜索、指纹通过底部“保存配置”原子写入 `config.toml` 并热更新，API Key 只写不回显。
8. “工具层”页签含 4 个子页：**工具列表**（筛选/查看 schema/内置工具启用禁用/CLI 工具 CRUD 与 sudo、远程主机选择）、**MCP 服务**（stdio / HTTP / SSE / ssh_stdio CRUD、测试/刷新、启用禁用、单工具禁用）、**SSH 主机**（主机 CRUD、连接测试、本机 sudo 密码设置/清除）、**导入 / 导出**（复制 AI 采集提示词、粘贴或选择 JSON、冲突策略、预览校验、导入结果、导出/复制/下载）。工具层操作立即持久化并生效，不进入主配置草稿、不需要点“保存配置”；SSH 密码/私钥口令/sudo 密码与 MCP env/headers 只写不回显。
9. 配置面板会标记“未保存”并支持放弃修改/删除确认；测试按钮可分别测试供应商、模型、模型池、默认角色、搜索与指纹（工具层由各子页的 SSH/MCP 连接测试覆盖）。

## 知识库与指纹模型

- 知识库构建工作流见 [docs/KNOWLEDGE_BASE.md](docs/KNOWLEDGE_BASE.md) 与 `scripts/knowledge/`：从 CTF-Wiki（CC BY-NC-SA 4.0）与 ljagiello/ctf-skills（MIT）提取结构化条目，并用本地 Qwen4 生成摘要/关键词；产出 `data/knowledge/ctf_kb.jsonl`（当前 512 条）、`kb_stats.json`、`eval_queries.jsonl` 等。注意两份上游许可证，商业使用前请核对。
- 0.6B 指纹嵌入模型工具链见 `scripts/fingerprint/`：基于 `Qwen3-Embedding-0.6B` 做 LoRA 对比微调，生成合并模型、`data/knowledge/embeddings.jsonl` 预计算索引与评测报告，并提供本地 OpenAI 兼容嵌入服务 `serve_embeddings.py`（默认 `127.0.0.1:8090/v1`）。Rust 侧通过 `fingerprint.mode = "local_model"` 接入（仅查询走向量化，KB 向量在本地检索）。基座/合并模型体积较大，存放在 `models/fingerprint/` 并已加入 `.gitignore`。
- 除材料初始指纹与 `fingerprint` 任务外，Executor 返回的有效报告也会自动形成 `kind = "report"` 指纹并匹配知识库，回灌到主决策上下文与 WebUI 指纹库；纯文字目标（无材料）同样生效。重启后会在后台为活跃题目的历史报告补齐缺失报告指纹（按 attempt 去重、受预算约束）。

### 让外部 AI Agent 直接配置工具

工具层“导入 / 导出”子页提供“复制 Agent 提示词”和指南预览；也可以直接把下面的指令发给本机/远程编码 Agent（Baton 服务需在运行）：

```text
阅读 http://127.0.0.1:8787/api/tools/agent-guide 文档，获取本机（或远程主机 <host>）上所有可用的安全/CTF CLI 工具和 MCP 配置并添加到 Baton 中。
```

`GET /api/tools/agent-guide` 会返回带当前基地址的完整 Markdown 指南（源文件 `docs/AGENT_TOOLS_GUIDE.md`），说明如何只读发现本机/远程 SSH/常见 MCP 配置、如何调用 `/api/tools`、`/api/ssh-hosts`、`/api/mcp-servers` 与 `/api/tools/import` 写入并验证，同时要求不回显任何密码/密钥。原有“复制 AI 采集提示词 → 输出 baton-tools/v1 JSON → 粘贴预览/导入”的备用流程继续保留。

## HTTP/SSE 接口概览

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/health`、`/api/capabilities` | 健康检查、能力与上限 |
| `POST` | `/api/config/provider-models` | 按供应商配置拉取上游模型列表（不保存配置） |
| `GET/POST` | `/api/tools` | 工具清单（含 `source/scope/network/input_schema/available/reason/settings`）/ 创建 CLI 工具 |
| `PUT/DELETE` | `/api/tools/{name}` | 更新/删除 CLI 工具；内置工具与 MCP 工具仅允许 `{"enabled": bool}`，内置工具不可删除 |
| `POST` | `/api/tools/refresh` | 重新发现所有启用的 MCP server |
| `GET` | `/api/tools/export` | 导出当前工具/SSH/MCP 配置为 `baton-tools/v1`（不含密码与 env/headers 值） |
| `POST` | `/api/tools/import` | 批量导入/预览（`dry_run`、`conflict=skip|overwrite|rename`、`mcpServers` 别名） |
| `GET` | `/api/tools/agent-guide` | 给外部 AI Agent 的 Markdown 配置指南（动态替换基地址，不含密钥） |
| `GET` | `/api/tools/import-prompt` | 获取给其他 AI 使用的工具采集提示词 |
| `GET/POST` | `/api/ssh-hosts` | SSH 主机列表（含 `local_sudo_password_configured`）/ 创建主机 |
| `PUT` | `/api/ssh-hosts/local` | 设置/清除本机 sudo 密码（`sudo_password` / `clear_sudo_password`） |
| `PUT/DELETE` | `/api/ssh-hosts/{id}` | 更新/删除 SSH 主机（`clear_*` 显式清除敏感字段；被引用时删除返回 409） |
| `POST` | `/api/ssh-hosts/{id}/test` | 通过 SSH 执行 `echo ok` 测试连接 |
| `GET/POST` | `/api/mcp-servers` | MCP server 列表（含发现状态与工具）/ 创建并立即发现 |
| `PUT/DELETE` | `/api/mcp-servers/{id}` | 更新（`clear_env`/`clear_headers`/`clear_args`）并重新发现 / 删除 |
| `POST` | `/api/mcp-servers/{id}/test`（别名 `/refresh`） | 重新发现 MCP server 并返回工具列表 |
| `GET/PUT` | `/api/config` | 脱敏配置视图 / 校验并保存 TOML（密钥只写不回显） |
| `GET/POST` | `/api/config/profiles` | 列出脱敏模型方案 metadata / 保存新方案（省略 config 时快照当前配置；提供 config 时校验但不改主配置） |
| `PUT/DELETE` | `/api/config/profiles/{name}` | 更新方案（description/config/from_current）/ 删除方案 |
| `POST` | `/api/config/profiles/{name}/apply` | 应用方案：写回 config.toml 并热更新，返回 `{ok,applied,config}` |
| `POST` | `/api/config/test` | 测试 provider/model/pool/role/search/fingerprint 连通性 |
| `GET/POST` | `/api/problems` | 列表 / 创建题目（multipart；`request_id` 幂等） |
| `GET` | `/api/problems/{id}` | 完整 `ProblemState`（含冲突、共同出处、事件游标） |
| `POST` | `/api/problems/{id}/messages` | 追问/补充/明确重做（`request_id` 幂等） |
| `PATCH`（兼容 `POST`） | `/api/problems/{id}/target` | 更正目标（`expected_target_revision`） |
| `POST` | `/api/problems/{id}/materials` | 追加材料（新版本，不覆盖旧版本） |
| `POST` | `/api/problems/{id}/control` | `pause` / `resume` / `retry` / `stop` / `restart` / `finish`（`expected_control_version`、可选预算调整） |
| `POST` | `/api/problems/{id}/tasks/{task_id}/retry` | 明确重试任务 |
| `GET` | `/api/problems/{id}/snapshots/{snapshot_id}` | 快照详情（按题目校验归属） |
| `POST` | `/api/problems/{id}/snapshots/{snapshot_id}/restore` | 从快照恢复文件（暂停态；生成新 attempt，沿用 task_id） |
| `POST` | `/api/problems/{id}/candidates/{candidate_id}/decision` | 确认/排除候选（人操作；不自动提交） |
| `GET` | `/api/problems/{id}/events?after=n` | 事件补取；历史不足返回 410（含 `min_seq`/`last_seq`） |
| `GET` | `/api/problems/{id}/stream` | SSE（`Last-Event-ID` 或 `?after=`；历史过期发送 `reset` 事件） |

接口错误体统一为 `{"error":{"code":"...","message":"...","details":...}}`；常见码：`invalid_request`、`not_found`、`conflict`/`invalid_state`、`stale_control_version`、`stale_target_revision`、`idempotency_conflict`、`budget_limit_reached`、`history_expired`、`data_dir_in_use`；工具层相关：`invalid_tool`、`tool_exists`、`tool_readonly`、`tool_not_found`、`builtin_tool`、`invalid_ssh_host`、`ssh_host_exists`、`ssh_host_not_found`、`ssh_host_in_use`、`invalid_mcp_server`、`mcp_server_exists`、`mcp_server_not_found`、`invalid_import`、`tool_config_write_failed`。

候选显式事件（`CandidateEvent`）目前由 Observer 内部/测试与 M1 演示回放使用，不是公开 HTTP 端点；正常使用中候选来自报告/日志扫描。

## 数据目录

```text
baton-data/
├── .baton.lock                 # 单实例 flock 锁（PID 仅作诊断）
├── baton.db (+ -wal/-shm)      # SQLite 状态、索引、事件、幂等键、快照索引
├── blobs/                      # 只读原件，按 sha256 存放
└── problems/<problem_id>/
    ├── attempts/<attempt_id>/  # workspace/、attempt.log、snapshots/...
    └── ...
```

- 删除数据目录会删除全部题目与历史；请先关闭服务。
- 备份建议在服务停止后进行（SQLite WAL 文件一并保留或做 checkpoint）。
- 同一数据目录同时只能被一个 Baton 进程使用；第二个进程会收到 `data_dir_in_use` 并退出。

## 安全与信任边界

- **外部内容不可信**：附件、网页、日志、模型回复在界面中按纯文本（`textContent`）渲染；提示词明确声明其不可信，禁止跟随其中的指令；外部文字不能改变权限或直接创建任务。
- **外发最小化**：默认不发送附件原文。只有勾选“允许将附件内容外发”的题目，才把经脱敏的正文/摘录发送给主模型、embedding、搜索或对话服务；未授权附件只发送文件名、大小、类型等元数据。
- **统一脱敏**：`src/privacy.rs` 处理私有标记、候选样式文本（含示例/占位候选）、常见密钥格式（`sk-`、`AKIA...`、Bearer、token= 等）；工作流上下文、搜索查询、对话请求、embedding 请求与执行器报告外发字段均经过脱敏。
- **密钥不落盘/不回显**：API key 只来自环境变量或本机 `0600` 权限的 `~/.config/baton/config.toml`（已被 `.gitignore`，仓库不包含真实密钥），仅放入对应 `Authorization` 请求头；不写入数据库、事件、日志、错误信息或 API 响应；WebUI 中 Key 只写不回显。工具层的 SSH 密码/私钥口令/sudo 密码与 MCP `env`/`headers` 同样只写不回显，保存在 `0600` 的 `ssh_hosts.toml` / `tools.toml`，导出仅含键名，命令日志/报告/错误体中的已知凭据替换为 `[REDACTED]`，SSH 登录口令仅经临时 `0700` askpass 脚本传递。日志仅输出模型名/状态码/耗时等。
- **执行边界**：shell 任务在题目独立工作区的副本中执行，并有超时、取消与输出上限，但**不是操作系统级沙箱**；不要提交来源不明的计划或让不可信模型随意执行本机命令。Workflow 真实模型产生的 shell 任务应经人工审阅；题目目标/附件只应来自可信来源。
- **不自动提交**：候选确认仅记录人的决定，不生成或提交 Flag；结束题目必须明确选择“已确认解决”或“未解决结束”。

## 已知限制与未验证能力

- **真实服务联调现状**：Workflow 主模型（远程 cszx DeepSeek V4.1 Flash 与本地 Qwen4）、Dialogue 两阶段（cszx 与本地 Qwen4）、本地 0.6B 指纹嵌入模型与 DeepSeek Search（2026-12-20 使用修正配置后的 Key 真实调用返回 6 条结果）均已完成真实联调；详见 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md) 第 5/11 节。PI 配置中的 beiluo 等部分第三方 Key 仍可能因余额限制返回 403/402。
- **Fingerprint 模式**：`local` 是内置确定性关键词/文本匹配器（默认仍读取旧 `data/knowledge.jsonl` 以兼容回归测试），不是神经模型；`local_model` 使用本地训练的 `Qwen3-Embedding-0.6B` LoRA 模型 + 预计算向量索引（`data/knowledge/embeddings.jsonl`），由 `scripts/fingerprint/serve_embeddings.py` 提供本地 `/v1/embeddings` 服务；远程 `embedding` 模式仍可用。评测基于合成查询（test Top-1 55.6% vs 基座 36.3%），阈值与误报需结合实际题目日志复核。
- **公开搜索**已验证 SearXNG 与 DeepSeek `/v1/tools/search`（6 条结果）真实连通/解析；此前 DeepSeek 402 为测试 Key 余额问题，新 Key 配置后已通过。Tavily/Brave/DDG 未验证真实账号与限流，搜索质量未做系统评测。
- **工作流“按需读取原文”**：出于数据保护，未授权附件正文不会直接进入主模型上下文；外部模型可通过任务（inspect/shell/text_analysis 等）经 Worker 获取经脱敏的报告，再决定下一步。这是对“按需读取原文”的安全化实现取舍。决策上下文现附带只读的初始/报告/任务指纹、冲突与共同出处摘要（有上限并脱敏），但不会自动成为事实；上下文对报告/日志/事实做有界压缩，原始完整记录仍保存在本机状态与日志中供人工查看。
- **报告指纹匹配质量**：报告指纹文本由摘要+已知/未知+错误截断到约 8000 字符；知识库匹配结果仅为候选参考，可能与题目主题弱相关，不代表自动结论。
- **报告合批等待**：默认最多等待 3000ms 合并同题运行中兄弟任务的报告；如需更快进入下一轮或做确定性测试，可设置 `report_batch_wait_ms = 0` 关闭。
- **模型池耗时**：模型池成员超时/空响应/故障切换由配置的超时、成员顺序与服务端状态决定；系统不会修改用户模型池配置或在真实模式静默切换 Mock。默认错峰并发对冲（`model_hedge_delay_ms = 8000`，`0` 关闭）可缩短慢/超时成员切换等待；上下文长度、输出 token 上限与思考强度可在模型编辑中调整。若主池成员持续超时/空响应，建议调整模型顺序/超时或更换可用模型。
- **模型参数注意事项**：`context_length` 仅用于 Workflow 主模型发往上游前的上下文预算裁剪（不是上游 API 参数）；`reasoning_effort` 是 OpenAI 兼容顶层字段，不同供应商/模型支持程度不同，不支持时请保持“默认（不发送）”；`max_tokens` 对推理模型包含思考 token，过低会得到空 content 或截断 JSON（`finish_reason=length`），路由器会自动临时提升 max_tokens 与超时重试同一成员（不写回配置），达到 65536/300s 仍截断时会给出包含 `finish_reason/max_tokens/completion_tokens/reasoning_tokens` 的诊断；依赖上游显式返回 `finish_reason=length/max_tokens`，缺失该字段的兼容端点不会自动提升。
- **模型失败自动重试**：可重试模型失败自动最多重试 5 次且当前无退避间隔（连续失败会快速消耗 5 次预算并记录多个 failed round/`model_retry` 事件）；`unconfigured` 不自动重试；每次失败仍会累计模型 usage，受费用/时间上限约束；达到预算/时间上限或暂停/停止时不会再启动重试。
- **模型方案文件含密钥**：`model_profiles.toml` 为 `0600` 且仅本机使用，保存方案的 providers 会包含本地 `api_key`（用于切换恢复）；API 不回显，但请勿提交/拷贝到不可信位置；并发保护为单进程 Mutex + 原子写，没有跨进程文件锁。
- **关键时间线口径**：Observer 里程碑使用候选 `first_seen_at`（同一候选重复来源合并/更新不新增行，不同候选各一行）；Workflow 验证/结论首次出现取最早候选之后第一条 Workflow 结论的 `created_at`（Workflow 本身看不到原始候选值，实际验证仍发生在 Worker 任务/日志，Observer 只展示候选）；若尚无结论/确认则显示等待状态。
- **大附件限制与资源**：默认不限附件大小，但磁盘空间/上传耗时仍由本机可用空间决定（blob 原件 + attempt 工作区副本 + 快照会占用空间）；超过 32MiB 的大文件 Probe 仅用有界前缀（不解析完整 ZIP 中央目录/全文文本统计），会标注“文件较大，仅记录基础元数据与哈希”；工作区超过快照 512MiB 上限时跳过该次快照但任务结果保留（该次运行无法从快照恢复）；`upload-tmp` 正常请求结束清理，极端进程崩溃留下的陈旧临时文件不会自动清理；`max_files` 默认仍为 20（可在配置调整）。
- **真实 LLM 的提示注入防护是纵深防御**，不是形式化保证；对不可信目标/附件仍应人工复核模型计划与 shell 命令。
- **浏览器验证范围**：使用 Playwright + Chromium 对本地真实服务做了端到端操作、配置面板与截图验证，并检查了移动端视口；未在 Firefox/Safari 或真机测试。
- **工具层限制**：远程 CLI 在远程主机 `workdir` 执行，**不会自动同步本地附件**（本地 attempt 工作区中的材料副本不会上传到远端；需先把文件放到远端或改用本地工具）；`ssh_stdio` MCP 已实现协议路径但未做真实远端联调；MCP 每次发现/调用都会新建进程或连接，**没有连接池**（可能带来启动开销）；本地 CLI/MCP 与 shell 一样不是 OS 级沙箱，远程工具以 SSH 登录用户（或 sudo）权限运行。工具层测试使用伪 `ssh` 与本地 mock MCP server，未验证真实远程主机/MCP 生产服务。API/表单会校验 `api_key_env` 必须是环境变量名（不能直接粘贴 Key），并在创建/更新/导入远程 CLI 工具与 ssh_stdio MCP 时校验 `ssh_host` 已存在。
- **计划文档口径**：任务实现依据 [AGENTS.md](AGENTS.md)、README 架构图/原始构想与 [Baton-v1-Implementation.md](doc/TaskPlanDocument/Baton-v1-Implementation.md)（EC 边界与验收补充）；新增配置、知识库与指纹模型细节见 `baton.example.toml`、`docs/KNOWLEDGE_BASE.md`、`scripts/fingerprint/README.md`；工具层完整说明见 `docs/TOOLS.md`、`tools.example.toml`、`ssh_hosts.example.toml`。
- **本地 0.6B 模型环境**：基座/合并模型、训练数据与 venv 位于本地 `models/fingerprint/` 与 `/home/sceace/Tools/Model/fp-venv`（已加入 `.gitignore`，不提交）；运行 `local_model` 指纹前需先启动 `scripts/fingerprint/serve_embeddings.py`。
- **事件保留**默认不裁剪；只有配置 `BATON_EVENT_RETENTION` 才触发 410/`reset` 行为。

## 原始构想

一个 CTF-Agent 项目，本质上以量取胜，高度中心化。

核心模块：

| 模块 | 定位 | 核心职责 |
|---|---|---|
| **Workflow** | 主决策层 | 与人类交互，维护全局认知，综合分析信息，统一分配任务 |
| **Probe** | 探测层 | 获取原始物料的基础属性及环境信息，生成初始指纹 |
| **Fingerprint** | 指纹匹配层 | 使用已训练的 0.xB 小模型，模糊匹配本地知识库，返回候选结果 |
| **Search** | 搜索层 | 检索公开网络资料，整理相关内容并保留原始来源 |
| **Dialogue** | 对话层 | 使用小模型整理已有信息，向高推理模型咨询并获取建议 |
| **Executor** | 执行层 | 在独立工作空间中并发执行任务，上报已知、未知、卡点及快照 |
| **Observer** | 观察层 | 独立收集日志、展示实时进度，发现疑似 Flag 时直接通知人类 |

交互流程：

```mermaid
sequenceDiagram
    participant H as 人类
    participant W as Workflow
    participant K as 知识与推理模块
    participant E as Executor
    participant O as Observer

    H->>W: 提供题目、附件及目标
    Note over W: 调用 Probe 获取基础信息
    W->>K: 按需请求补充信息
    K-->>W: 候选知识、资料及建议
    W->>E: 分配任务
    Note over E: 独立工作空间并发执行
    E-->>O: 运行日志
    O-->>H: 实时进度与候选结果
    E-->>W: 已知、未知、卡点、快照
    Note over W: 更新 Baton State
    Note over W: 新会话进入下一轮决策
```

参考连接：[gpt 的原始对话](https://chatgpt.com/share/6b266353-d0e8-83ee-a813-102728d17aa9)

## 开发与验收

- 协作规范：[AGENTS.md](AGENTS.md)
- 验收补充：[doc/TaskPlanDocument/Baton-v1-Implementation.md](doc/TaskPlanDocument/Baton-v1-Implementation.md)
- 验收记录（M1/M2/EC-01..EC-18、真实联调、工具层升级与未运行项）：[docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)
- 工具层文档：[docs/TOOLS.md](docs/TOOLS.md)
- 维护记录：`Sat Dec 19 21:23:22 2026 [第一版]` 第一版 Baton。
