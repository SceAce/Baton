# dsh-baton-layers

Baton 三层的**临时 DSH 插件实现**：在独立分支上以 TypeScript 移植 Baton 的

- **工具层**（`tools.toml` 本地 CLI 工具目录、校验、模板渲染与本地执行）
- **指纹层**（KB V2 发布包校验、本地关键词匹配、embedding、local_model、RRF 融合、历史引用解析）
- **对话层**（organizer → reasoning 两阶段、SharePolicy 脱敏、失败环节诊断）
- **搜索层**（SearXNG / Tavily / Brave / DuckDuckGo / DeepSeek，查询脱敏、URL 合并去重与来源链）
- **观察层**（独立监听每次工具结果/参数的疑似 Flag，人工确认或排除；本地 JSON 持久化、事件去重、来源合并）
- **自动指纹缓存**（`session/event` 维护每个会话的 situation digest；30 秒 ticker 只预热变化 digest；
  不主动推送，由 `baton_fingerprint_peek` 按需读取；同 digest 命中缓存，过期时同步补算，超时回退 stale；
  digest 上限 800 字，分段保留 目标≤120 / 最近两条观察各≤150 / 假设尾部≤200，peek 返回实际 `digest`）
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
- **`baton_tool_run` hints**：仅在 `ok:false`、超时、输出截断或 Web scanner 空结果时追加 `hints` 数组（不改变执行语义/退出码），提示检查部分 stdout/stderr、去掉过滤重跑、软404 基线与二进制 200 等；4 个 Web fuzz 工具（ffuf/dirsearch/gobuster/feroxbuster）的 `prompt_usage` 已更新为带具体坑点的版本。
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
```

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

- 配置中相对路径（如 `kb_path`、`index_path`）**相对配置文件所在目录**解析。
- `[fingerprint]` 未指定 `kb_path` 时默认使用 `<configDir>/data/knowledge.jsonl`；该文件缺失时回退到插件内嵌的 16 条 KB（`assets/knowledge.jsonl`）。
- API key 支持 `api_key` 或 `api_key_env`（运行时读取环境变量，不写入日志/错误）。
- 对话层可直接在 `[dialogue]` 写 legacy 字段 `base_url/api_key/api_key_env/small_model/reasoning_model`，也可使用统一 `[providers/models/pools/roles]` 中的 `dialogue_organizer` / `dialogue_reasoning` 角色。
- `[search]` 对应 Baton 搜索层（`provider/base_url/api_key/api_key_env/timeout_secs/max_results/count/need_content/rewrite_query/event_terms/ori_question/localization`）。
- 本机已从 `~/.config/baton` 迁移 `config.toml`（模型/provider/pool/role、fingerprint、search、dialogue）与 `tools.toml` 到 `~/.dsh/config/baton-layers/`，文件权限 0600；其中 `kb_path` / `index_path` 已改写为仓库内数据文件的绝对路径。原有 `~/.config/baton` 保持不变。

## 注册的工具

| 工具 | 说明 |
|---|---|
| `baton_fingerprint_status` | 指纹层状态/后端/配置检查；本地文件校验，不发起网络请求。 |
| `baton_fingerprint_match` | 自由文本或材料匹配（`local` / `embedding` / `local_model` + `fusion`），返回候选、分数、来源、匹配字段与固定 KB 引用；候选透传 v2 卡片字段：`when`、`steps`、`verify`、`pitfalls`、`negative_result_checks`、`commands`、`highlights`、`trap_tags`、`difficulty`、`tech_kind`、`evidence_wp`、`review_status`（旧卡为空则省略）。 |
| `baton_fingerprint_peek` | 取回本会话后台预热的指纹快照：同 digest 返回 `source:"cache"`（带 `age_ms` 与 `digest`），digest 变化当场补算（≤4s），超时返回旧快照并标 `stale:true`；不往对话里推送消息。 |
| `baton_kb_resolve_reference` | 解析 KB 固定版本历史引用（撤回/授权/归档版本校验，不回退到当前版本）。默认 `authorized=false`；需要读取内容时显式传 `authorized=true`。 |
| `baton_dialogue_ask` | 两阶段对话咨询，返回建议、依据与每步状态/错误/用量。 |
| `baton_search` | 调用搜索层查询公开搜索服务；按 SharePolicy 脱敏后剥离当前赛事/赛季噪声（保留版本/CVE/引号/标识符），返回实际发送的 `query`、合并来源后的结果与状态（未配置/超时/错误/无结果）。 |
| `baton_tools_list` | 工具层目录与可用性（内置元数据 + 本地 CLI），含 warnings。 |
| `baton_tool_run` | 执行 `tools.toml` 中 enabled 且 `scope="local"` 的本地 CLI 工具：按模板渲染、POSIX shell 转义、会话工作目录、干净环境、输出上限与超时；非零退出/超时/截断/Web scanner 空结果时返回 `hints`。 |

## 控制面板

从 DSH Web UI 左侧边栏点击 **Baton Layers**（打开主面板）即可使用；**设置 → Baton Layers** 中也保留同一面板入口。侧栏条目由插件的客户端入口注册到 `sidebar.panellist`，实测在 Web UI 中直接固定显示（无需进入「更多」菜单）。面板监听 `uiSession` 的当前选中会话：切换会话时自动清空各页的临时调试结果并重新加载当前会话的观察层桶（总览观察卡片与「观察 → 会话范围」都会显示当前会话 id）。面板分为 7 个页签：

- **总览**：Layer Map 能力卡片（含观察层与嵌入服务状态）、状态 pills、KB 加载状态、配置文件信息与计数、**模型路由引导**开关（`[guidance]`）、最近调试结果。
- **指纹**：**本地嵌入服务**卡（启动/停止、PID、健康、日志，以及可直接编辑并保存的 `script_path`/`python_path`/`host`/`port`/`start_timeout_secs`）；完整编辑 `[fingerprint]`（mode / kb_path / index_path / base_url / model / api_key_env / 只写 api_key / min_score / max_candidates / timeout / fusion / kb_share_allowed），展示 KB 全部状态字段，并可直接测试文本匹配。
- **搜索**：编辑 `[search]` 全部字段（provider / base_url / api_key_env / 只写 api_key / timeout / max_results / count / need_content / ori_question / localization），展示 provider 状态并可执行真实测试搜索。
- **对话**：编辑 legacy `[dialogue]` 字段与角色解析状态，展示两阶段调试结果（每步状态、模型、耗时、字符数、usage、错误）。
- **工具**：内置工具启停、37+ 本地 CLI 工具的筛选/新增/编辑/删除/开关/标签/模板，以及只渲染不执行的命令预览。
- **模型**：角色路由可视化与下拉选择、providers（含只写密钥与清除）、models 全参数、pools 管理；模型/角色状态解析结果实时展示。
- **观察**：**会话范围**切换（当前会话 / 其他会话桶 / 全部会话聚合）、候选 Flag 列表（按状态筛选：全部/待确认/已确认/已排除）、来源（工具名 / call_id / 行号 / 摘录）、首次与决定时间、确认为 Flag / 排除 / 恢复待确认、清除已排除或清空全部、手动扫描任意文本；重复扫描同一文本不会产生重复候选。

所有保存操作通过 Host 路由 `PUT /baton-layers/api/config` / `PUT /baton-layers/api/tools` 原子写入 0600 文件并热重建运行时，失败会回滚原文件；配置中已保存的密钥永远不会返回给浏览器。观察层 API（`/baton-layers/api/observer*`）同样要求 owner 权限。路由仅在 Web profile 存在 `webServer` 时注册（headless 不受影响）。

## 观察层（Observer）

- 插件监听 DSH 的 `tools/result` 事件：每次成功工具调用（包括原生 `bash`、文件工具和 DSH MCP 工具如 `mcp__ida-pro-mcp__*`）的文本结果都会离线扫描 `flag{...}` / `CTF{...}` 等形态；命中后写入候选池并去重。
- 也监听 `tools/pre-execute` 的工具参数（例如 bash 命令、写入内容），在结果回显前即可记录疑似 Flag；任何异常都被吞掉，不会影响工具调用。
- 复用 Baton 的检测规则：按行定位、300 字符摘录窗口、跳过 C/C++ `*_t{数字}`、`try{...}` / `struct{...}` / LaTeX / 正则体 / CSS 声明 / 空白与纯点号占位符；引号 `'` 与 `"` 不再作为代码特征（修复 `DASCTF{...'...}` 类漏报）；`0CTF{...}` 这类数字开头前缀按完整值捕获；JSON 转义里的 `\nflag{...}` 还原为 `flag{...}`，不产生 `nflag{...}` 假值。
- `baton_search` 的查询与结果属于外部不可信参考资料，不进入候选池（避免 Flysystem `AbstractAdapter{}` 一类代码片段误报）；`tools/pre-execute` 来源记为 `kind = "input"`，便于与工具结果区分。
- **按会话分桶**：每个会话一个独立候选文件 `observer/sessions/<bucket>/candidates.json`（`<bucket>` 为 session id，非法字符会被哈希）；没有 session 归属的事件落入 `_global` 桶。面板读取时按当前选中的 DSH 会话取桶（`?session=`），「全部会话」视图才聚合所有桶；不同会话的候选互不混淆。旧版 `observer/candidates.json` 中有数据时，首次打开会迁移到 `_global` 桶。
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
- `dialogue`：两阶段 mock 流程、organizer 失败回退、reasoning 失败/畸形 JSON 诊断、未配置/全脱敏不调用模型、建议与引用上限。
- `search`：provider 端点归一化、URL 合并/追踪参数清理、查询脱敏、DeepSeek/SearXNG/Tavily/Brave/DuckDuckGo mock 响应、错误/无结果/未配置区分。
- `tools`：模板解析与 shell 转义、配置校验（拒绝 remote）、ToolManager 目录/校验/可用性、本地 CLI 执行（干净环境、非零退出、截断、取消、失败/截断/Web scanner 空结果的 `hints`）。
- `panel`：状态脱敏（不泄露密钥）、配置写入/回滚/保留未知段、工具保存保留 remote 条目、owner 路由鉴权与命令预览。
- `observer`：检测形态/CJK/行号、跳过代码构造与 `*_t{数字}`、长行摘录窗口、规范化、候选入库/重复事件幂等/来源合并/持久化重载、人工决定与清除、工作区相对日志的安全读取（拒绝 `..`、绝对路径、符号链接）、`tools/result` 与 `tools/pre-execute` 钩子集成，以及 **ObserverHub 按会话分桶**（隔离、跨桶聚合、跨桶按 id 决定、会话键哈希防路径逃逸）。
- `plugin`：8 个工具注册（含 `baton_fingerprint_peek`）、默认内嵌 KB 状态查询、配置目录加载、legacy 对话字段、工具执行入口、`systemPrompt` 引导段注册与 `enabled=false` 行为。
- `fingerprint_auto`：自动缓存首次 peek 补算、同 digest 命中/age、digest 变化 fresh、并发 single-flight、超时 stale、digest 规范化与长度上限。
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
