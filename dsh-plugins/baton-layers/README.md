# dsh-baton-layers

Baton 三层的**临时 DSH 插件实现**：在独立分支上以 TypeScript 移植 Baton 的

- **工具层**（`tools.toml` 本地 CLI 工具目录、校验、模板渲染与本地执行）
- **指纹层**（KB V2 发布包校验、本地关键词匹配、embedding、local_model、RRF 融合、历史引用解析）
- **对话层**（organizer → reasoning 两阶段、SharePolicy 脱敏、失败环节诊断）
- **搜索层**（SearXNG / Tavily / Brave / DuckDuckGo / DeepSeek，查询脱敏、URL 合并去重与来源链）
- **观察层**（独立监听每次工具结果/参数的疑似 Flag，人工确认或排除；按会话分桶、按创建时间排队并显示会话标题；侧边栏会话行徽标 + 悬停小窗直接展示候选 Flag，无需点进面板；本地 JSON 持久化、事件去重、来源合并。输入参数使用更严格的模板过滤 `inv{i}`/`entry_{i:04d}`/`sample_flag{...}`，`ctf2_submit_flag` 入参不生成候选；工具输出过滤 `splice_from_pipe_{begin,end,next}` 等代码形态）
- **自动指纹缓存**（`session/event` 维护每个会话的 situation digest；30 秒 ticker 只预热变化 digest；
  不主动推送，由 `baton_fingerprint_peek` 按需读取；同 digest 命中缓存，过期时同步补算，超时回退 stale；
  digest 上限 800 字，分段保留 目标≤120 / 最近两条观察各≤150 / 假设尾部≤200，peek 返回实际 `digest`；digest 会剥离附件元数据、原始 `ls -la`、本地绝对路径、URL 与 flag 形态，避免把 `file_id`/`expires_at`/目录列表带入缓存）
- **Trap 防坑层**（`tech:trap-*` 卡 + 常驻 guidance + 工具结果 hints + 六方向离线回放评测）：
  不把单次空/非零/超时/截断/过滤结果当成“不存在”，通过基线、raw bytes、正交通道与具体复核步骤降低假阴性。

同时在 DSH 中提供 **Baton Layers 控制面板**：既可从 **左侧边栏的 Baton Layers 入口** 直接打开（主面板），也在 **设置 → Baton Layers** 中保留入口；warm editorial 风格，不使用大范围蓝绿 hack 配色，用于查看状态、编辑配置、管理本地工具与模型路由、直接调试指纹/搜索/对话，并处理观察层候选 Flag。

目标是在 DSH 中先可用；未来 Rust 侧接口整理好后，可替换内部实现而不改 DSH 侧工具名、参数与配置目录布局。

## 范围与限制（当前临时版）

- 只支持 **Linux 本地** CLI 工具；**不移植 SSH / 远程工具 / MCP server**（`tools.toml` 中 `scope="remote"`、`ssh_host`、`mcp_servers` 会被跳过或忽略并给出 warning；`use_sudo` 运行时拒绝）。原 Baton `mcp_servers`（`ida-pro-mcp`、`angr-mcp`、`zen`）已移除出插件 `tools.toml`，改为在 DSH profile patch 中用原生 `@deepseek-ai/dsh-mcp-client` 挂载。
- 不移植 Baton 的 Workflow / Engine / Executor / State / 快照 / WebUI；**观察层**已以 DSH 插件形式移植：监听 `tools/result` 与 `tools/pre-execute` 的文本，提取疑似 Flag 候选并持久化到 `<configDir>/observer/candidates.json`，面板中人工确认/排除（不会自动提交，也不改写事实）。
- 工具层的 9 个内置任务类型（`text_analysis`、`inspect`、`shell`、`search`、`fingerprint`、`dialogue`、`model_probe`、`remote_probe`、`read_evidence`）以**目录/元数据**形式出现在 `baton_tools_list` 中；本插件不执行内置任务类型（`baton_tool_run` 只执行本地 CLI 工具）。其中指纹与对话能力通过独立工具 `baton_fingerprint_*` / `baton_dialogue_ask` 提供；通用 shell/文件操作使用 DSH 原生工具。
- 模型路由移植了 provider/model/pool/role 解析、顺序 failover、超时、OpenAI-compatible chat/embeddings、错误与用量统计；暂未移植模型池 hedge、自动 max_tokens 升级、provider 冷却与自动重试策略。
- `fingerprint.mode = "local_model"` 沿用 Baton 的外部嵌入端点语义。面板「指纹」页提供**本地嵌入服务**卡：可直接启动/停止 `scripts/fingerprint/serve_embeddings.py`（仅 loopback、只终止本面板启动的进程、启动前先探测端口避免接管外部服务），并显示 PID、健康状态与日志尾部。未配置路径时自动探测 `BATON_FP_PYTHON`/`BATON_FP_SCRIPT` 与本机 fp-venv 布局；也可把服务留在 DSH 之外自行运行。
- **自动启动嵌入服务**：Web profile 加载插件时，若 `fingerprint.mode = "local_model"`、`embedding_service.enabled/auto_start = true` 且 `fingerprint.base_url` 的 host/port 与 `embedding_service.host/port` 一致，插件会在后台 `ensureStarted`：已有健康服务（外部或已有进程）时 no-op 不接管，启动失败只写入面板状态不抛给宿主，headless profile 不自动启动。面板「指纹」页可关闭 `auto_start`。
  - 自动启动与面板「启动服务/停止服务」按钮**共享同一个 `EmbeddingServiceSupervisor`**：自动拉起后，面板「指纹 → 本地嵌入服务」会显示 `运行中（本面板托管）`、PID、启动时间与日志；启动过程中显示 `启动中` 并每 1.5 秒自动刷新状态；失败显示 `错误` 与 error/log_tail；面板的「停止服务」也可以停止自动拉起的进程。
- 搜索层支持 `searxng` / `tavily` / `brave` / `duckduckgo` / `deepseek`，会发起真实网络请求（可能产生费用）；面板调试按钮会直接调用当前配置。
- 搜索层在 SharePolicy 脱敏之后做确定性 query 清理（`[search] rewrite_query` 默认 true，`event_terms` 默认 `["DASCTF"]`）：剥离当前赛事/赛季/填充词，保护引号短语、CVE/CWE、版本号、文件名、路径/类名/标识符与操作符；剥空则保留原文；DeepSeek 发生改写时把原脱敏 query 作为 `ori_question` 发送；结果返回实际 `query` 与 `query_notes`。默认 `count = 10`、`max_results = 6`，为合并去重留候选余量。
- **Trap 防坑协议常驻 guidance**：明确“一个空/非零/超时/截断/被过滤的结果不是不存在”；要求检查 `exit_code`/`stderr`/`truncated`/过滤参数，并用正交通道复核（Web 随机不存在路径基线、软404、200 二进制魔数；Pwn readelf/objdump；RE 多编码/解包；Crypto raw bytes；取证 raw+多解析器）；遇到症状时用 `baton_fingerprint_match` 检索 trap 卡，记录“在 X 条件下未找到”而非“不存在”。
- **`baton_tools_list` 分层标注**：每个工具视图新增 `call_via`（CLI → `baton_tool_run`；builtin → `native`）与 `material_upload_required`（DSH 会话里 CLI 工具传绝对路径即可，无需先上传 Baton 材料），减少模型把 `requires_materials` 误读为前置门槛。
- **`ida_headless` 参数修正**：`info/funcs/strings/imports/exports` 可省略 `target`（默认 `-`），`format` 可省略（默认 `json`）；`decompile/disasm/xrefs` 仍强制 `target` 且给出明确错误；wrapper 对缺失 target/未知 action 直接 fail-fast。输入 schema 的 `required` 只保留 `action`/`filename`。
- **`baton_tool_run` hints**：仅在 `ok:false`、超时、输出截断、Web scanner 空结果，或 pcap 工具空/非零/超时/截断/触达上限时追加 `hints` 数组（不改变执行语义/退出码），提示检查部分 stdout/stderr、去掉过滤重跑、软404 基线与二进制 200、pcap 先 overview 看全部端口等；4 个 Web fuzz 工具（ffuf/dirsearch/gobuster/feroxbuster）的 `prompt_usage` 已更新为带具体坑点与 `extra_args` 用法的版本。
- **受控 `extra_args`**：`baton_tool_run` 的 CLI 工具输入新增可选 `extra_args`（`string[]`），仅对 4 个 Web fuzz 工具（ffuf/gobuster/dirsearch/feroxbuster）开放；每个工具有独立 flag/值格式白名单，未知 flag、孤立位置参数、含空白/分号/`$`/反引号/管道/重定向/引号/换行的值会被拒绝。校验后的参数以 POSIX shell 单引号形式追加到模板命令末尾；其他工具传 `extra_args` 会得到明确的“不支持”错误。详见下文「受控 extra_args」。
- **pcap 分诊**：新增只读 `scripts/tools/pcap_triage.py`（`pcap_triage`，catalog 条目）；classic pcap 纯 Python 解析，pcapng 回退 scapy（本机 tshark/tcpdump/capinfos 均缺失）。支持 `overview`/`conversations`/`streams`/`dns`/`http`/`strings`，不写盘、不联网、不执行包内内容，默认最多 5 万包/20 秒/256 KiB 输出，工具层另有 1 MiB 兜底。详见下文「pcap 分诊工具」。
- **dialogue base_url 归一化**：legacy `[dialogue].base_url` 仅当无路径或根路径时自动补 `/v1`（`https://host`/`https://host/` → `https://host/v1`），已带 `/v1` 或自定义非根路径（如 `/api`）保持不变；仅作用于 dialogue，不改 provider 的 `base_url` 语义。安装器 `--check-only` 会增加非阻断的 dialogue preflight（GET `<normalized>/models`，5s 超时，不输出 key/响应体）。
- `local_model` 保留了与 Rust 版一致的“本地端点”语义（发送 query 前脱敏），但当前未强制 loopback；若配置指向远端地址，请自行确认外发边界（与 Rust 审计报告中的风险一致）。
- 插件不读写 Baton 的 SQLite/State；配置只从插件配置目录读取。

## 安装

插件是纯 ESM TypeScript（Node 原生类型剥离运行），没有运行时 npm 依赖；需要当前 DSH 的 Node 版本支持直接导入 `.ts`（本机 Node 26 已验证）。

推荐直接用仓库的一键安装（同时处理 KB/模型、`config.toml`、`tools.toml` 自动发现和 8090 嵌入服务）：

```sh
# 在 Baton 仓库根目录
./scripts/install-dsh-baton-layers.sh --profile web
# 仅检查已有安装
./scripts/install-dsh-baton-layers.sh --check-only --profile web
# 跳过 dialogue 端点探测（或设置 BATON_SKIP_DIALOGUE_PREFLIGHT=1）
./scripts/install-dsh-baton-layers.sh --check-only --profile web --skip-dialogue-preflight
```

安装脚本在配置/服务校验之后、`--check-only` 时也会运行轻量 **dialogue preflight**：仅当 `[dialogue]` 同时配置了 `api_key`（或可用的 `api_key_env`）与 `base_url` 时，对归一化后的 `<base_url>/models` 发一次 GET（5 秒超时、不跟随重定向、不输出 key/响应体）。HTTP 200 记 OK；401/403/超时/其他错误记 WARN 并提示检查 key/模型/base_url，**不会**让安装失败，也不会修改用户 `config.toml`。

完整说明与「交给另一个 Agent 的安装/验收提示词」见：
[`docs/DSH_BATON_LAYERS_INSTALL.md`](../../docs/DSH_BATON_LAYERS_INSTALL.md) 与根 [`README.md`](../../README.md)。
Release 资产、模型复用和故障排查也在该文档中。

```sh
# 在仓库根目录，链接到某个 DSH profile（profile 名按需替换；使用临时 DSH_HOME 可先试装）
dsh plugin --profile <profile> add /absolute/path/to/Baton/dsh-plugins/baton-layers

# 检查组合树里出现 dsh-baton-layers 层
dsh --profile <profile> --dump-config
```

`cordis.patch.yml` 会插入：

```yaml
- insert:
    - id: baton-layers
      name: dsh-baton-layers
      config:
        configDir: !!js dshPath('config', 'baton-layers')
```

`configDir` 默认即 `$DSH_HOME/config/baton-layers`（默认 `~/.dsh/config/baton-layers`）。如需覆盖，可在 profile 的 `cordis.patch.yml` 中按 `id: baton-layers` 覆盖 config（注意 patch 替换整段 config）。

## 配置目录

默认：`~/.dsh/config/baton-layers/`（或 `$DSH_HOME/config/baton-layers/`）

```
config.toml   # providers/models/pools/roles + [fingerprint] + [dialogue] + [search]
tools.toml    # 本地 CLI 工具与内置工具禁用列表
model_profiles.toml  # 从 ~/.config/baton 复制的模型方案（参考保留）
observer/candidates.json  # 观察层候选 Flag 状态（自动创建，0600）
```

示例见 `examples/config/config.toml` 与 `examples/config/tools.toml`。

`config.toml` 还支持：

- `[embedding_service]`：`enabled` / `auto_start` / `script_path` / `python_path` / `host`（仅 loopback）/ `port` / `extra_args` / `start_timeout_secs`。
- `[guidance]`：`enabled` 与可选 `extra`，控制注入 DSH 系统提示词的分层调用引导。
- `[fingerprint]` 的 trap 补检索（P1）：`trap_supplement`（默认 `true`；设为 `false` 关闭证据→症状补检索）与 `trap_timeout_ms`（默认 `8000`，且不超过主 `timeout_secs`）；也支持调用级 `matchText(..., { trapSupplement:false })`。auto fingerprint 固定用单次主检索（避免超 4s peek 预算），peek 只返回主候选。

- 配置中相对路径（如 `kb_path`、`index_path`）**相对配置文件所在目录**解析。
- `[fingerprint]` 未指定 `kb_path` 时默认使用 `<configDir>/data/knowledge.jsonl`；该文件缺失时回退到插件内嵌的 16 条 KB（`assets/knowledge.jsonl`）。
- API key 支持 `api_key` 或 `api_key_env`（运行时读取环境变量，不写入日志/错误）。
- 对话层可直接在 `[dialogue]` 写 legacy 字段 `base_url/api_key/api_key_env/small_model/reasoning_model`，也可使用统一 `[providers/models/pools/roles]` 中的 `dialogue_organizer` / `dialogue_reasoning` 角色。
  - **base_url 归一化**：`[dialogue].base_url` 没有路径或只有根路径时自动补 `/v1`（`https://host`、`https://host/` → `https://host/v1` → 请求 `/v1/chat/completions`）；已带 `/v1` 或任何自定义非根路径（如 `https://host/api`）保持原样（请求 `/api/chat/completions`）。该规则只作用于 legacy dialogue 配置；`[providers.*].base_url` 仍按 provider 自身的 `openai_compatible` 规则处理，不改变既有行为。
  - 对应的安装器 preflight 见「安装」一节；它使用同一套归一化规则（根路径补 `/v1`，`/api` 保持），因此 `[dialogue].base_url` 未写 `/v1` 时也能探测正确端点。
- `[search]` 对应 Baton 搜索层（`provider/base_url/api_key/api_key_env/timeout_secs/max_results/count/need_content/rewrite_query/event_terms/ori_question/localization`）。
- 本机已从 `~/.config/baton` 迁移 `config.toml`（模型/provider/pool/role、fingerprint、search、dialogue）与 `tools.toml` 到 `~/.dsh/config/baton-layers/`，文件权限 0600；其中 `kb_path` / `index_path` 已改写为仓库内数据文件的绝对路径。原有 `~/.config/baton` 保持不变。

## 注册的工具

| 工具 | 说明 |
|---|---|
| `baton_fingerprint_status` | 指纹层状态/后端/配置检查；本地文件校验，不发起网络请求。 |
| `baton_fingerprint_match` | 自由文本或材料匹配（`local` / `embedding` / `local_model` + `fusion`），返回候选、分数、来源、匹配字段与固定 KB 引用；候选透传 v2 卡片字段：`when`、`steps`、`verify`、`pitfalls`、`negative_result_checks`、`commands`、`highlights`、`trap_tags`、`difficulty`、`tech_kind`、`evidence_wp`、`review_status`（旧卡为空则省略）。证据型查询主候选无 trap 卡时，额外返回 `trap_candidates`（仅 `tech_kind=trap`，最多 3）与可复用 `trap_query`；主 `candidates` 排序不变。 |
| `baton_fingerprint_peek` | 取回本会话后台预热的指纹快照（仅主候选，不触发 trap 补检索）：同 digest 返回 `source:"cache"`（带 `age_ms` 与 `digest`），digest 变化当场补算（≤4s），超时返回旧快照并标 `stale:true`；不往对话里推送消息。需要 trap 卡/症状查询建议时用 `baton_fingerprint_match`。 |
| `baton_kb_resolve_reference` | 解析 KB 固定版本历史引用（撤回/授权/归档版本校验，不回退到当前版本）。默认 `authorized=false`；需要读取内容时显式传 `authorized=true`。 |
| `baton_dialogue_ask` | 两阶段对话咨询，返回建议、依据与每步状态/错误/用量。 |
| `baton_search` | 调用搜索层查询公开搜索服务；按 SharePolicy 脱敏后剥离当前赛事/赛季噪声（保留版本/CVE/引号/标识符），返回实际发送的 `query`、合并来源后的结果与状态（未配置/超时/错误/无结果）。 |
| `baton_tools_list` | 工具层目录与可用性（内置元数据 + 本地 CLI），含 warnings。 |
| `baton_tool_run` | 执行 `tools.toml` 中 enabled 且 `scope="local"` 的本地 CLI 工具：按模板渲染、POSIX shell 转义、会话工作目录、干净环境、输出上限与超时；Web fuzz 工具支持受控 `extra_args`；非零退出/超时/截断/Web scanner 空结果/pcap 空或触达上限时返回 `hints`。 |

## 受控 extra_args（Web fuzz）

CTF2 实测发现固定模板无法追加 `-ac` / `--exclude-length` / `-e .zip` 等必要过滤参数。现在 `baton_tool_run` 的 CLI 输入可传可选 `extra_args: string[]`（schema 中为可选 array of strings），**仅**以下 4 个工具开放：

| 工具 | 允许的 flag（白名单） | 值格式 | 示例 |
|---|---|---|---|
| `ffuf` | `-ac`（无值）、`-e`、`-fs`、`-fl`、`-fw`、`-fc` | 扩展名列表 / 数字或范围列表 / 3 位状态码或范围列表 | `extra_args:["-ac","-e",".zip,.bak"]` |
| `gobuster` | `--exclude-length`、`--xl`、`-x`、`--extensions`、`--force`（无值） | 长度/范围列表 / 扩展名列表 | `extra_args:["--exclude-length","28","-x","zip,bak"]` |
| `dirsearch` | `-e`、`--extensions`、`-f`、`--force-extensions`、`-x`、`--exclude-status` | 扩展名列表 / 状态码或范围列表 | `extra_args:["-e","zip,bak","-f"]` |
| `feroxbuster` | `-x`、`--extensions`、`-B`、`--collect-backups`（可选值）、`-C`、`--filter-status` | 扩展名列表 / 状态码或范围列表 | `extra_args:["-x","zip,bak"]`、`["--collect-backups"]` |

- **按实际工具帮助校准**：ffuf 的 `-x` 是代理参数（不是扩展名），因此**不在**白名单内，扩展名请用 `-e`；ffuf 也没有 `--exclude-length`（用 `-fs`），gobuster 才有 `--exclude-length`/`--xl`。dirsearch 的 `-x` 是 `--exclude-status` 的别名；feroxbuster 的 `-B` 是 `--collect-backups` 的别名、`-C` 是 `--filter-status`。
- **值格式**：扩展名列表匹配 `^[A-Za-z0-9_.-]+(,[A-Za-z0-9_.-]+)*$`；数字/长度列表支持 `28`、`100-200`、`10,20`；状态码列表支持 `404`、`403,404`、`500-599`。长 flag 也支持 `--flag=value` 单 token 形式（如 `--exclude-length=28`）。
- **拒绝规则**：未知 flag、孤立的位置参数、缺少值、非字符串/非数组、空字符串、单 token >128 字符、总长度 >400 字符、超过 24 项，以及值/flag 中含空白、分号、`$`、反引号、管道、重定向、引号、括号、反斜杠或控制字符，都会返回明确的 `input.extra_args ...` 错误，不会生成部分命令。
- **命令拼接**：通过校验的 token 会逐个用 POSIX 单引号转义后追加到模板命令末尾（与模板占位符同一套 `escapeShellArg`），例如：

  ```text
  '/usr/bin/ffuf' -w '/tmp/words.txt' -u 'http://target/FUZZ' '-ac' '-e' '.zip,.bak'
  ```

  校验发生在渲染前；不会把原始字符串直接拼进 shell。
- **其他工具**：`echoer`/`pcap_triage`/`nmap` 等未开放工具传 `extra_args`（即使在 `baton_tool_run` 里）会被明确拒绝：`工具 X 不支持 extra_args：仅 ffuf、gobuster、dirsearch、feroxbuster 开放受控 extra_args；其他工具请使用模板字段或 DSH bash`。白名单外的 fuzz 参数仍请走 DSH `bash` 并保留原始输出。
- 实现位于 `src/tools.ts`：`EXTRA_ARGS_PROFILES`、`extraArgsProfileFor`、`validateExtraArgs`、`buildCustomToolInputSchema`、`validateCustomToolInput`、`ToolManager.renderCommand`。`tools_catalog.json` 与本机 `tools.toml` 的 4 个工具 `prompt_usage` 已同步说明 `extra_args`。

## pcap 分诊工具（`pcap_triage`）

本机没有 tshark/tcpdump/capinfos；`pcap_triage` 是只读的 pcap/pcapng 分诊脚本，经 `baton_tool_run` 调用（catalog 条目 `pcap_triage`）：

```sh
# 通过 baton_tool_run（filename 必须是绝对路径；cwd 是当前会话目录）
# tool: pcap_triage, input: {"filename": "/abs/path/capture.pcap", "mode": "overview"}
# 或直接运行脚本
python3 scripts/tools/pcap_triage.py --file /abs/path/capture.pcap --mode overview
python3 scripts/tools/pcap_triage.py --file capture.pcap --mode dns
python3 scripts/tools/pcap_triage.py --file capture.pcap --mode streams --top 10
```

`args_template` 为 `--file {filename} --mode {mode}`：通过 `baton_tool_run` 调用时 `filename` 与 `mode` 都是模板必填项（`filename` 建议绝对路径，也接受相对当前 cwd 的路径；首轮传 `mode=overview`）；直接运行脚本时 `--mode` 省略默认 `overview`。模式：

| mode | 输出 |
|---|---|
| `overview`（默认，先跑） | 文件大小/格式/linktype、包数、时间范围、协议分布（包数/字节/占比）、top 双向会话（`IP:端口 <-> IP:端口`、包数/字节/时长）、DNS/HTTP 摘要 |
| `conversations` | 全部双向会话（`--top` 控制数量，默认 20），含 TCP/UDP/ICMP/IP 会话 |
| `streams` | 按方向聚合的 TCP/UDP 流：包数/字节/载荷字节 + 可打印载荷预览（二进制比例高时附 hex 前缀）；**不做完整 TCP 重组** |
| `dns` | UDP/TCP 53（含 5353/5355）DNS 消息：id、查询名/类型、rcode、回答（A/AAAA/CNAME/NS/PTR/TXT/MX/SRV/SOA，支持压缩指针） |
| `http` | TCP 载荷中的 HTTP 请求/响应首行、状态码、Host/Content-Type/Length/Server 等摘要（按包解析，不做完整重组） |
| `strings` | 载荷中的可打印 ASCII（>=4）与 UTF-16LE 字符串，去重、带方向上下文 |

- **只读/安全**：脚本只以 `rb` 打开输入；不写任何文件（无临时文件/导出）、不联网、不执行/反序列化包内容；pcapng 走 scapy 时会把 `XDG_CACHE_HOME`/`XDG_CONFIG_HOME`/`XDG_DATA_HOME` 指向 `/dev/null`，避免 scapy 导入时写 `~/.cache/scapy`（已用空 `HOME`/工作目录验证零落盘）；拒绝目录、设备、FIFO、套接字，符号链接只在目标为普通文件时只读解析；所有来自抓包的内容（DNS 名、HTTP 行、预览）都会转成终端安全文本，避免控制字符/ANSI 注入。
- **解析后端**：classic pcap（LE/BE、微秒/纳秒）用**纯 Python** 解析（无第三方依赖）；pcapng 回退到 **scapy**（本机 2.8.0）。若缺少 scapy，classic pcap 仍可解析，pcapng 会明确报错 `pcapng 需要 scapy`。支持 linktype：Ethernet（含 VLAN）、Raw IP、Linux SLL/SLL2、BSD loopback；其他 linktype 仍统计包数/字节并在输出中提示未解析 L3/L4。
- **有界**：默认 `--max-packets 50000`、`--max-seconds 20`（软超时，保留部分结果并标 `reached=max_seconds`）、`--top 20`、输出上限 256 KiB（`--max-output-bytes`，可调至 1 MiB）；工具层另有 1 MiB 输出上限与 60s 超时。触达上限时输出 `limit_note`，不能据此判定“无流量/不存在”。
- **错误**：文件不存在/为空/非普通文件、格式不支持（含 magic）、pcap 截断、pcapng 缺 scapy、非法参数均以中文错误写入 stderr 并 exit 2，stdout 为空；正常/触达上限 exit 0。
- **catalog/安装器复现**：`scripts/install/tools_catalog.json` 的 `pcap_triage` 条目带 `script: "scripts/tools/pcap_triage.py"` 与 `command: "pcap-triage"`；`scripts/install/configure_tools.py` 遇到 `script` 条目会生成 `wrappers/pcap-triage`（`exec <当前 python> <repo>/scripts/tools/pcap_triage.py "$@"`），并写入 `tools.toml` 的 `path`。因此重新运行安装器并加 `--force-config`（会先备份现有 `tools.toml`），或直接执行 `python3 scripts/install/configure_tools.py --catalog scripts/install/tools_catalog.json --output ~/.dsh/config/baton-layers/tools.toml --wrappers-dir ~/.dsh/config/baton-layers/wrappers`，即可复现本机 `~/.dsh/config/baton-layers/tools.toml` 中的条目，无需手工修改 `~/.local/bin`。已有安装若未加 `--force-config`，安装器按原策略保留现有 `tools.toml`，此时新工具不会自动出现。本机 `tools.toml` 更新前已备份为 `tools.toml.bak-p1-<timestamp>`。
- **hints**：`baton_tool_run` 在 pcap 工具非零退出、空输出、超时、工具层截断，或脚本输出显示 `packets: 0` / `reached=max_packets|max_seconds` / `[output truncated` 时追加 pcap 提示：先跑 `overview` 看协议/时间/全部端口会话，再选 `conversations/streams/dns/http/strings`，必要时用 bash 加 `--max-packets/--top`。

## 控制面板

从 DSH Web UI 左侧边栏点击 **Baton Layers**（打开主面板）即可使用；**设置 → Baton Layers** 中也保留同一面板入口。侧栏条目由插件的客户端入口注册到 `sidebar.panellist`，实测在 Web UI 中直接固定显示（无需进入「更多」菜单）。面板监听 `uiSession` 的当前选中会话：切换会话时自动清空各页的临时调试结果并重新加载当前会话的观察层桶（总览观察卡片与「观察 → 会话范围」都会显示当前会话 id）。面板分为 7 个页签：

- **总览**：Layer Map 能力卡片（含观察层与嵌入服务状态）、状态 pills、KB 加载状态、配置文件信息与计数、**模型路由引导**开关（`[guidance]`）、最近调试结果。
- **指纹**：**本地嵌入服务**卡（启动/停止、PID、健康、日志，以及可直接编辑并保存的 `script_path`/`python_path`/`host`/`port`/`start_timeout_secs`）；完整编辑 `[fingerprint]`（mode / kb_path / index_path / base_url / model / api_key_env / 只写 api_key / min_score / max_candidates / timeout / fusion / kb_share_allowed），展示 KB 全部状态字段，并可直接测试文本匹配。
- **搜索**：编辑 `[search]` 全部字段（provider / base_url / api_key_env / 只写 api_key / timeout / max_results / count / need_content / ori_question / localization），展示 provider 状态并可执行真实测试搜索。
- **对话**：编辑 legacy `[dialogue]` 字段与角色解析状态，展示两阶段调试结果（每步状态、模型、耗时、字符数、usage、错误）。
- **工具**：内置工具启停、39 个本地 CLI 工具（含 `pcap_triage`）的筛选/新增/编辑/删除/开关/标签/模板，以及只渲染不执行的命令预览。
- **模型**：角色路由可视化与下拉选择、providers（含只写密钥与清除）、models 全参数、pools 管理；模型/角色状态解析结果实时展示。
- **观察**：**会话范围**按创建时间倒序排队（当前会话置顶），会话 chip 显示真实标题 + 短 ID（悬停显示完整标题/会话 ID/创建时间/计数）；默认只显示当前会话和有候选的会话，其余无候选会话折叠，可“显示全部”或按标题/ID 筛选；候选 Flag 旁带小会话 ID 徽标（悬停显示对应标题）；候选 Flag 列表（按状态筛选：全部/待确认/已确认/已排除）、来源（工具名 / call_id / 行号 / 摘录）、首次与决定时间、确认为 Flag / 排除 / 恢复待确认、清除已排除或清空全部、手动扫描任意文本；重复扫描同一文本不会产生重复候选。

所有保存操作通过 Host 路由 `PUT /baton-layers/api/config` / `PUT /baton-layers/api/tools` 原子写入 0600 文件并热重建运行时，失败会回滚原文件；配置中已保存的密钥永远不会返回给浏览器。观察层 API（`/baton-layers/api/observer*`）同样要求 owner 权限。路由仅在 Web profile 存在 `webServer` 时注册（headless 不受影响）。

## 观察层（Observer）

- 插件监听 DSH 的 `tools/result` 事件：每次成功工具调用（包括原生 `bash`、文件工具和 DSH MCP 工具如 `mcp__ida-pro-mcp__*`）的文本结果都会离线扫描 `flag{...}` / `CTF{...}` 等形态；命中后写入候选池并去重。
- 也监听 `tools/pre-execute` 的工具参数（例如 bash 命令、写入内容），在结果回显前即可记录疑似 Flag；任何异常都被吞掉，不会影响工具调用。
- 复用 Baton 的检测规则：按行定位、300 字符摘录窗口、跳过 C/C++ `*_t{数字}`、`try{...}` / `struct{...}` / LaTeX / 正则体 / CSS 声明 / 空白与纯点号占位符；引号 `'` 与 `"` 不再作为代码特征（修复 `DASCTF{...'...}` 类漏报）；`0CTF{...}` 这类数字开头前缀按完整值捕获；JSON 转义里的 `\nflag{...}` 还原为 `flag{...}`，不产生 `nflag{...}` 假值。
- `baton_search` 的查询与结果属于外部不可信参考资料，不进入候选池（避免 Flysystem `AbstractAdapter{}` 一类代码片段误报）；`tools/pre-execute` 来源记为 `kind = "input"`，便于与工具结果区分。
- **按会话分桶**：每个会话一个独立候选文件 `observer/sessions/<bucket>/candidates.json`（`<bucket>` 为 session id，非法字符会被哈希）；没有 session 归属的事件落入 `_global` 桶。面板读取时按当前选中的 DSH 会话取桶（`?session=`），「全部会话」视图才聚合所有桶；不同会话的候选互不混淆。旧版 `observer/candidates.json` 中有数据时，首次打开会迁移到 `_global` 桶。
- **会话标题与创建时间**：Host 从 `sessionPersistence.list()` 读取各会话 `header.createdAt`（10s 缓存），通过 `/baton-layers/api/state`、`/observer` 的 `session_meta` 返回；Client 从 DSH `sessions` 服务订阅会话目录（`displayTitle`/`title`），两者按去掉 `session-` 前缀的会话键合并，所以旧的无前缀桶也能匹配到当前会话标题。无 catalog/meta 时回退为短 ID / 最近更新时间。
- **侧边栏小窗（不点进面板也能看到 flag）**：注册 `sidebar.session.row.trailing`（非交互徽标 `⚑ N` / `✓ N`，悬停会话时由宿主隐藏）与 `sidebar.session.row.hover`（原生会话悬停卡内显示最多 3 条待确认 flag、会话短 ID、待确认/总数、“在观察层查看 →”按钮）；`/observer/summary` 每 5s 轮询一次，只在有候选的会话上带 `pending_candidates`（最多 3 条），不跨会话合并。自动指纹 `peek` 仍只做主检索。
- **低开销摘要 API**：`GET /baton-layers/api/observer/summary` 返回 `counts`、每桶 `counts/pending_candidates/latest_at` 与 `session_meta`；`GET /observer` 与 `/state` 同时带 `session_meta`。194 桶/291 候选时约 55KB。
- **会话列表订阅**：Client 通过 `ctx.get('sessions')` / `ctx.inject(['sessions'])` 订阅 `sessions.list`；只读目录，不 retain/打开会话。
- **跨会话同值合并**：聚合视图按规范化值（candidate id）合并各桶记录，合并 `sources` / `session_ids` / 首末时间，状态优先级 `confirmed > pending > excluded`；聚合视图下的决定应用到所有含该值的桶，单会话视图只改当前桶。
- 每个候选按规范化值与材料版本分组；同一 `event_id`（工具名 + call_id + 索引）重放不会重复告警；同一值来自不同工具/调用会合并来源；人工决定（`pending`/`confirmed`/`excluded`）持久化且不会被新来源覆盖。
- 观察层不自动提交、不自动确认、不改写任何事实；候选数据保存在 `<configDir>/observer/candidates.json`（0600，原子写）。

## 测试

```sh
cd dsh-plugins/baton-layers
node --test test/*.test.ts
```

测试覆盖：

- `privacy`：私有标记/密钥/候选 Flag 脱敏与查询清洗。
- `fingerprint`：KB 解析校验、v2 卡片字段解析/候选透传（`when/steps/verify/pitfalls/negative_result_checks/commands/trap_tags/evidence_wp`，不再因与 `steps`/`commands` 重复而隐藏 `highlights`/`verify`）、本地匹配评分/边界、内嵌回退、KB V2 发布包（CURRENT/manifest/APPROVED/哈希/撤回）、`resolve_reference` 各状态、embedding 外发门控与 mock 请求、local_model 索引与 meta 校验（含 `doc_text_version` 不一致 fail-closed）、RRF 融合。
- `fingerprint_trap_suggest`：证据→症状 trap 补检索（领域/症状识别、仅 `tech_kind=trap`、去重/排除主候选、top 3、症状查询不重复、主失败/超时/500 不补、per-call `{trapSupplement:false}`、`external_calls`/`usage` 如实记账、主候选排序逐字段不变、local/local_model/embedding 与 `matchMaterial` 的 `material_version_id`）。
- `dialogue`：两阶段 mock 流程、organizer 失败回退、reasoning 失败/畸形 JSON 诊断、未配置/全脱敏不调用模型、建议与引用上限，以及 **[dialogue] base_url 归一化**（根路径补 `/v1`、`/v1` 与自定义 `/api` 保持不变；router 层与 mock server 黑盒两种验证）。
- `search`：provider 端点归一化、URL 合并/追踪参数清理、查询脱敏、DeepSeek/SearXNG/Tavily/Brave/DuckDuckGo mock 响应、错误/无结果/未配置区分。
- `tools`：模板解析与 shell 转义、配置校验（拒绝 remote）、ToolManager 目录/校验/可用性（`call_via` / `material_upload_required`）、本地 CLI 执行（干净环境、非零退出、截断、取消、失败/截断/Web scanner 空结果的 `hints`）、`ida_headless` 省略 target/format 的 schema/默认值/错误路径。
- `extra_args`：4 个 Web fuzz 工具的 schema/白名单/值格式/最大数量与长度、`--flag=value`、渲染后 shell 单引号转义、未知 flag/孤立值/缺值/注入 payload 拒绝、非支持工具（含 `pcap_triage`）明确拒绝、执行时作为字面 argv 传入，以及 catalog prompt_usage 同步。
- `pcap_triage`：合成 classic pcap 覆盖 `overview`/`conversations`/`dns`/`http`/`streams`/`strings`、时间/协议/会话/DNS 压缩指针/HTTP 头/字符串、只读（内容+mtime+目录不变）、相对路径与符号链接、缺失/格式不支持/截断/目录/空文件错误、`--max-packets`/`--max-seconds`/`--max-output-bytes` 上限、pcapng+scapy 与缺 scapy 行为、`configure_tools.py` 生成 wrapper、`baton_tool_run` 风格执行与 pcap hints。
- `panel`：状态脱敏（不泄露密钥）、配置写入/回滚/保留未知段、工具保存保留 remote 条目、owner 路由鉴权与命令预览。
- `observer`：检测形态/CJK/行号、跳过代码构造与 `*_t{数字}`、**输入模板噪声（`inv{i}`/`entry_{i:04d}`/`sample_flag{...}`）与工具输出代码形态（`splice_from_pipe_{...}`）过滤、`ctf2_submit_flag` 输入跳过**、长行摘录窗口、规范化、候选入库/重复事件幂等/来源合并/持久化重载、人工决定与清除、工作区相对日志的安全读取（拒绝 `..`、绝对路径、符号链接）、`tools/result` 与 `tools/pre-execute` 钩子集成，以及 **ObserverHub 按会话分桶**（隔离、跨桶聚合、跨桶按 id 决定、会话键哈希防路径逃逸）。
- `plugin`：8 个工具注册（含 `baton_fingerprint_peek`）、默认内嵌 KB 状态查询、配置目录加载、legacy 对话字段、工具执行入口、`systemPrompt` 引导段注册与 `enabled=false` 行为。
- `fingerprint_auto`：自动缓存首次 peek 补算、同 digest 命中/age、digest 变化 fresh、并发 single-flight、超时 stale、digest 规范化与长度上限；**digest 脱敏**（剥离附件元数据、`ls -la`、本地路径、URL、flag 形态）。
- `plugin`：**137 tests** 全量通过（含 `trap_suggest` 12、`extra_args` 9、`pcap_triage` 12、dialogue base_url 1、observer summary 1、panel session_meta 1、client observer/sidebar 2；新增 `ida_headless` 参数 1、observer 过滤 2、digest 1）。
- `service_guidance`：服务配置校验（仅 loopback / 端口 / 超时）、脚本与解释器缺失时拒绝启动、不接管外部监听、启动等待健康、只停止自己启动的进程、并发启动只 spawn 一次、启动超时保留失败原因、请求停止后状态为 stopped、启动中子进程提前退出立即失败并带日志尾部、插件卸载时中断启动并回收子进程（无 unhandledRejection）、超时子进程的迟到 exit 不会清掉新子进程；引导文本（含 false-negative traps 协议）与动态配置求值；`[embedding_service]` 与 `[guidance]` 解析。
- `panel`：`[guidance]` 与 `[embedding_service]` 通过 `PUT /config` 真正写盘并热重建。

### Trap 回放评测（独立于插件单测）

```sh
# 六方向 + 跨方向检索/卡片契约/确定性 fixture；默认 full，smoke 为快速门禁
python3 scripts/eval/run_trap_eval.py --tier smoke
python3 scripts/eval/run_trap_eval.py --tier full
```

- 用例：`data/knowledge/eval/trap_cases.jsonl`（当前 14 条，7 条 smoke；web/pwn/reverse/crypto/misc/forensics + cross）。
- 注册表：`data/knowledge/trap_registry.jsonl`（当前 14 个 trap，含默认行为/复核方式/对应卡片/用例/severity）。
- 每例检查：症状 query 命中预期 trap 卡 top-3、卡片字段契约（steps/pitfalls/negative_result_checks/verify/commands/trap_tags/sources）、确定性 fixture（软404+二进制200、UTF-16 strings、base64、zip 尾部数据、附加 zip、mock Web 基线）。
- 基线：`data/knowledge/eval/trap_baseline.json`；依赖 8090 嵌入服务（query 向量）与当前 KB/索引。

已用临时 `DSH_HOME` + 本机 loopback SSE mock 模型验证：DSH profile 可加载该包，模型请求中列出全部 8 个 `baton_*` 工具，并能实际调用 `baton_fingerprint_status`。另外用 headless Chrome 实际打开 DSH Web UI：左侧边栏出现 **Baton Layers** 入口，点击直接打开主面板；切换全部 7 个页签（含观察层）渲染无异常；预置 observer 候选后观察层正确显示 `待确认 1` 与候选详情；`/baton-layers/api/state` 在 owner 会话下返回迁移后的配置状态。

安装器 dialogue preflight 已用本地 mock HTTP server 验证：根 base_url 请求 `/v1/models`、显式 `/v1` 与 `/api` 保持、200→OK、401→WARN（非阻断）、超时 5s→WARN（非阻断）、无配置/无 key→SKIP、`--skip-dialogue-preflight` 与 `BATON_SKIP_DIALOGUE_PREFLIGHT=1` 跳过，且输出不泄露 key/响应体。本机 `--check-only` 实测 `GET https://www.aivalux.com/v1/models -> HTTP 200`。

## 目录结构

```
dsh-plugins/baton-layers/
  package.json / cordis.patch.yml / README.md
  assets/knowledge.jsonl          # 与 Baton data/knowledge.jsonl 相同的内嵌回退 KB
  examples/config/{config,tools}.toml
  src/
    index.ts                      # Cordis 插件入口与工具注册
    config.ts / toml.ts           # 插件配置目录与 TOML 读取
    types.ts / privacy.ts / llm.ts
    dialogue.ts
    search.ts
    tools.ts
    observer.ts
    runtime.ts / panel.ts
    service.ts / guidance.ts
    fingerprint/
      release.ts local.ts embedding.ts local_model.ts fusion.ts index.ts
      auto.ts                     # 自动指纹缓存（digest 版本化 + 30s 预热 + peek）
  test/*.test.ts               # 含 service_guidance.test.ts / fingerprint_auto.test.ts
  lib/client.js                   # DSH 设置面板浏览器侧 bundle（lazy-CJS）
```

相关仓库文件（不在插件目录内）：

- `scripts/tools/pcap_triage.py`：只读 pcap/pcapng 分诊脚本（可执行；经 catalog `script` 条目安装为 `wrappers/pcap-triage`）。
- `scripts/install/tools_catalog.json`：`pcap_triage` 条目与 Web fuzz 工具的 `extra_args` prompt_usage。
- `scripts/install/configure_tools.py`：解析 catalog，包括 `script` 条目 wrapper 生成；`--help` 可查看选项。
- `scripts/install-dsh-baton-layers.sh`：安装/校验，含 dialogue preflight 与 `--skip-dialogue-preflight`。
