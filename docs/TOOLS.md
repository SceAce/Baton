# Baton 工具层（ToolsManager）使用与配置指南

工具层把**内置 9 个工具**、**用户自定义的本地/远程 CLI 安全工具**以及 **MCP 工具**统一注册到同一个目录中。Workflow 只从该目录选择工具；Prompt 生成、计划校验、Executor 执行前校验、HTTP API 与 WebUI 工具管理都读取同一份实时目录，配置修改后无需重启即可生效。

> 配置文件与凭据分离：主配置在 `~/.config/baton/config.toml`，工具层在 `~/.config/baton/tools.toml`，SSH 主机与 sudo 凭据在 `~/.config/baton/ssh_hosts.toml`。后两者均以 `0600` 权限原子写入，通常包含只写敏感字段。仓库不包含真实密钥；示例见仓库根目录 `tools.example.toml` 与 `ssh_hosts.example.toml`。

## 1. 架构与工作方式

```text
Workflow 模型（选择工具名 + input）
        │
        ▼
ToolManager（Arc<RwLock<目录>>，热更新）
  ├─ route_table() ─────────────────► Workflow 系统提示中的分轮路由表（可用性 + 相关性排序）
  ├─ resolve_tool() / validate_input() ► 严格计划校验（未知/禁用/非法输入整份拒绝）
  ├─ render_command() / MCP binding ─► Executor 任务派发
  └─ status_views() ────────────────► GET /api/tools 与 WebUI 工具层
```

- **路由表（v1）**：规划器每轮根据 `AppConfig` 计算 `search` / `dialogue` / `fingerprint` 的可用性，结合当前目标/报告摘要对 CLI/MCP 工具做关键词相关性排序；内置工具（可用时）固定列出，自定义工具最多列出 12 个（受总字符预算约束），未列出的数量与不可用工具及原因会在提示中说明。工具条目附带必填字段、材料需求、网络属性、远程标记与超时提示；不可用工具不会被静默当作可用，也不阻断模型按诊断需要派发一次后由执行器报告明确故障原因。
- **`requires_materials`**：自定义 CLI/MCP 工具声明 `requires_materials = false` 时，Executor 不把题目材料复制到其工作区（快照保持轻量）；计划校验拒绝为不需要材料的工具声明 `requirements`。
- **`fingerprint` 文本查询**：内置 `fingerprint` 工具的 `input` 支持可选 `query`（自由文本描述/假设），直接走 `FingerprintService::match_text` 检索知识库；不提供 `query` 时继续按 `material_id` / `filename` / 默认材料行为匹配。
- **Probe 模型与远程探测工具**：`model_probe` 用 `exploration` 角色只读分析材料元数据/允许分享的摘录，返回 summary/observations/fingerprint_text/knowledge_queries/suggested_focus，结果写入报告与 `kind="model"` 指纹，不自动成为事实；`remote_probe` 对用户明确提供的单一 `http/https` URL 或 `host:port` 做一次有界探测（不跟随重定向、限时、正文上限 64KiB、敏感响应头脱敏），`analyze=true` 且 `[probe]` 启用时再用 Probe 模型分析响应。`model_probe` 在 `[probe] enabled=false` 或 Mock 模式下明确失败/不可用，不会静默调用模型。
- **只读背景证据工具 `read_evidence`**：`kind` 支持 `report`（按 report_id 读取完整报告摘要/known/unknown/blockers/error/日志与快照引用）、`task_log`（按 report_id 读取对应任务日志有界前缀）、`snapshot_file`（按 snapshot_id + 快照内相对路径读取清单内文件）与 `task_ledger`（任务台账：状态、尝试次数、重复抑制次数、最近报告引用与摘要）。所有读取按题目归属校验路径，跨题快照/路径越界被拒绝，输出经脱敏并按 `max_chars`（200–20000，默认 4000）截断。
- **相关测试**：`tools::tests::route_table_*`、`workflow::validate::tests::rejects_requirements_for_tools_that_do_not_use_materials`、`tests/tools_crud.rs::custom_tool_without_materials_skips_workspace_copy`、`tests/probe_tools.rs`（模型 Probe 成功/未启用显式失败、远程探测单请求/脱敏/非法目标拒绝）、`probe::model::tests`（严格 JSON/截断/脱敏）。

- **内置工具**：`text_analysis`、`inspect`、`shell`、`search`、`fingerprint`、`dialogue`、`model_probe`、`remote_probe`、`read_evidence`。可启用/禁用，但不能改写定义或删除。
- **CLI 工具**：`source = "cli"`，在 `tools.toml [cli_tools.<name>]` 中定义。`scope = "local"` 表示本机执行，`scope = "remote"` 表示经 SSH 在远程主机执行。支持增删改查、启用/禁用和热更新。
- **MCP 工具**：由 `[mcp_servers.<id>]` 连接并发现，工具名固定为 `mcp__<server_id>__<tool_name>`（`source = "mcp"`）。单个 MCP 工具只能启用/禁用；删除对应 MCP server 会同时移除其工具与禁用记录。
- **内部机制（面向使用者可忽略）**：CLI 与 MCP 工具在任务层使用 `TaskKind::Custom`，真实工具名放在 `input._tool`。Workflow 直接输出工具名（如 `checksec` 或 `mcp__filesystem__read_file`），校验器会强制写入并覆盖 `_tool`，Executor 按同一名称解析后执行。MCP 工具参数按发现到的 JSON Schema 做类型/必填/枚举/长度等基础校验；CLI 工具参数按 `args_template` 占位符校验，未知字段会被拒绝。
- **热更新**：API 写入成功后立即更新共享目录；Workflow 规划器、校验器与 Executor 持有同一 `ToolManager` 句柄，下一轮计划/任务即可使用新工具或看到禁用状态。运行中任务已解析的 `ToolSpec` 不受影响。
- **启动时 MCP 发现**：服务启动会对所有启用的 MCP server 做一次最多约 5 秒的发现尝试；失败只记录状态，不阻塞启动。运行中也可通过 `POST /api/tools/refresh`、`POST /api/mcp-servers/{id}/test`（或其别名 `/refresh`）重新发现。

### 1.1 工具可用性

`GET /api/tools` 的每个工具包含 `source`、`scope`、`network`、`enabled`、`available`、`reason` 等字段：

- 内置 `search` / `dialogue` / `fingerprint` 按当前主配置判断是否已配置。
- 远程 CLI 工具要求引用的 SSH 主机存在且启用。
- MCP 工具要求 server 启用、工具未被禁用，且最近一次发现状态为 `ok`；否则给出“尚未发现”或具体错误。
- CLI 工具自身可用性为 `true`；路径是否存在、认证是否齐全在执行/测试时报告。

## 2. 配置文件与路径

| 文件 | 默认路径 | 覆盖方式 | 内容 |
|---|---|---|---|
| 主配置 | `~/.config/baton/config.toml` | `--config <path>` 或 `BATON_CONFIG` | 服务、限制、供应商、模型、池、角色、搜索、指纹 |
| 工具层 | 与主配置文件同目录的 `tools.toml`（默认 `~/.config/baton/tools.toml`） | `BATON_TOOLS_CONFIG` | 内置工具禁用列表、CLI 工具、MCP server |
| SSH / sudo 凭据 | 与主配置文件同目录的 `ssh_hosts.toml`（默认 `~/.config/baton/ssh_hosts.toml`） | `BATON_SSH_HOSTS_CONFIG` | 本机 sudo 密码、SSH 主机与密码/私钥口令/sudo 密码 |

补充：

- 若用 `--config /path/config.toml`，默认读取 `/path/tools.toml` 与 `/path/ssh_hosts.toml`，除非环境变量覆盖。
- `tools.toml` 与 `ssh_hosts.toml` 由 API 修改时总是原子写入并强制 `0600`。
- 旧主配置中的 `[tool_settings]` / `[custom_tools]` **不再生效**：加载时被忽略，下一次保存主配置时会被移除。请迁移到 `tools.toml` / `ssh_hosts.toml`。
- 运行 SSH 的二进制可由 `BATON_SSH_BIN` 覆盖；默认优先 `/usr/bin/ssh`，否则使用 `PATH` 中的 `ssh`（测试使用该变量注入伪 ssh）。

## 3. `tools.toml` Schema

```toml
[settings]
disabled_builtins = []          # 例如 ["dialogue"]
disabled_mcp_tools = []         # 例如 ["mcp__filesystem__write_file"]

[cli_tools.<name>]
# 见 3.1

[mcp_servers.<id>]
# 见 3.2
```

### 3.1 CLI 工具字段（`[cli_tools.<name>]`）

`<name>` 必须匹配 `^[a-z][a-z0-9_-]{0,47}$`：小写字母开头，可含小写字母、数字、下划线和连字符，最多 48 字符；不能是内置工具名，也不能以保留前缀 `mcp__` 开头。创建后名称不可修改。

| 字段 | 类型 | 默认值 | 说明与限制 |
|---|---|---|---|
| `title` | string | 必填 | 显示名称，1–100 字符 |
| `description` | string | 必填 | 用途说明，1–1000 字符 |
| `scope` | `"local"` / `"remote"` | `local` | 本地执行或经 SSH 远程执行 |
| `path` | string | 必填 | 可执行文件路径（本地/远程，≤1024 字符，不能含换行/控制字符）。Python 脚本形式写解释器路径，脚本与参数写进 `args_template` |
| `args_template` | string | `""` | 参数模板，≤4000 字符；`{field}` 为输入占位符；可留空表示无参数 |
| `prompt_usage` | string? | 自动生成 | 注入 Workflow 系统提示的调用说明，≤4000 字符；省略时生成 `{"field":"..."}；description` |
| `timeout_secs` | integer | `60` | 1–600 秒 |
| `requires_materials` | bool | `true` | 是否声明为依赖附件材料的工具（用于 Prompt/UI 元数据与列表徽标；本地 CLI 工具在本次尝试的工作区执行，工作区中会有附件副本） |
| `use_sudo` | bool | `false` | 是否提权执行（本地用 `sudo -S`；远程在远程主机用 `sudo -S`） |
| `ssh_host` | string? | 无 | `scope = "remote"` 时必填，必须引用 `ssh_hosts.toml` 中合法的主机 ID |
| `enabled` | bool | `true` | 禁用后保留定义但不可被计划/执行 |
| `tags` | string[] | `[]` | 最多 20 个，单个 ≤50 字符，用于筛选与展示 |

#### 参数模板 `{field}` 规则

- 占位符名必须匹配 `[A-Za-z_][A-Za-z0-9_]*`；不能使用保留名 `_tool`；不能出现空占位符 `{}`、嵌套/未闭合花括号。与占位符无关的普通花括号文本同样会被拒绝。
- 模板中的字面参数由配置者编写；每个占位符的输入值在运行时做 POSIX shell 单引号转义（单引号写作 `'\''`），`path` 本身也会被单引号转义。因此应把每个动态值作为独立参数或 `--flag={field}` 使用，而不要依赖未转义的 shell 语法。
- `input` 必须是 JSON 对象，只允许包含模板声明的占位符字段（及内部 `_tool`）；所有占位符字段都必填、必须是非空字符串，空字符串、缺失、未知字段都会在校验阶段被拒绝。
- 工具描述、标题与状态不会自动转换为可执行命令；真正的命令由 `path` + 渲染后的 `args_template` 组成。

### 3.2 MCP Server 字段（`[mcp_servers.<id>]`）

`<id>` 使用与工具 ID 相同的规则（`^[a-z][a-z0-9_-]{0,47}$`）。

| 字段 | 类型 | 默认值 | 说明 |
|---|---|---|---|
| `title` | string | 空 / 回退为 ID | ≤100 字符 |
| `description` | string | `""` | ≤1000 字符 |
| `transport` | string | `"stdio"` | `stdio` / `http` / `sse` / `ssh_stdio` |
| `enabled` | bool | `true` | 禁用后不发现、不调用其工具 |
| `path` | string? | 无 | `stdio` 必填：本地可执行文件路径；`ssh_stdio` 必填：远程可执行文件路径 |
| `args` | string[] | `[]` | 最多 64 项，单项 ≤4000 字符，不能含 NUL |
| `cwd` | string? | 无 | `stdio` 进程工作目录；`ssh_stdio` 远程工作目录（缺省用主机 `workdir`） |
| `env` | table | `{}` | `stdio` 子进程环境变量；最多 64 项，键不能为空、不能含 `=`/NUL，值不能含 NUL。只写字段 |
| `url` | string? | 无 | `http` / `sse` 必填：合法 `http`/`https` URL |
| `headers` | table | `{}` | HTTP 请求头；最多 64 项，名称需为合法 header token，值不能含 CR/LF/NUL。只写字段 |
| `ssh_host` | string? | 无 | `ssh_stdio` 必填：引用 `ssh_hosts.toml` 中主机 ID |
| `timeout_secs` | integer | `15` | 1–120 秒，作用于发现和单次调用 |

MCP 协议行为：

- `stdio`：本地启动子进程，JSON-RPC 2.0 over stdin/stdout；发送使用按行 JSON，读取兼容按行 JSON 与 `Content-Length` 分帧；忽略服务器通知/无关 stdout 日志；stderr 仅保留末尾 8 KiB 用于错误诊断。
- `http` / `sse`：向同一 `url` POST JSON-RPC，发送 `Accept: application/json, text/event-stream`，解析 JSON 响应、JSON 数组响应或 `text/event-stream` 响应；自动捕获并回传 `Mcp-Session-Id`。
- `ssh_stdio`：通过系统 `ssh` 在远程主机 `workdir`（或 `cwd`）中 `exec` 远程可执行文件，标准输入输出承载 MCP JSON-RPC；远程主机需已安装该 server。该 transport 使用 SSH 登录认证，不支持额外 sudo 提包。
- 每次“发现”与“每次工具调用”都会新建连接/进程并重新 `initialize`，当前**没有连接池**；进程组在超时、取消或 drop 时被终止。stdio/ssh_stdio 的 stderr 与输出、HTTP 错误体中的已知环境变量/请求头/SSH 凭据会被替换为 `[REDACTED]`。
- 工具列表支持 `nextCursor` / `next_cursor` 分页（最多 50 页）；工具名非法（非 `[A-Za-z0-9_.-]`、超过 64 字符）或组合名超过 128 字符会被跳过。
- MCP 工具调用对 `http` / `sse` / `ssh_stdio` 计为外部调用（`external_calls`）；本地 `stdio` 不计。

## 4. `ssh_hosts.toml` Schema

```toml
[local]
sudo_password = "replace-me"    # 可省略；只写字段

[hosts.<id>]
title = "Devbox"
host = "192.168.1.20"
port = 22
user = "ctf"
auth = "password"               # "password" | "key"
password = "replace-me"         # auth=password 时使用；只写字段
private_key_path = "~/.ssh/id_ed25519"  # auth=key 时必填；支持 ~/ 展开
key_passphrase = "replace-me"   # 可选；只写字段；未配置时使用 BatchMode=yes
sudo_password = "replace-me"    # 可选；只写字段；远程 sudo 优先使用，缺省回退 password
workdir = "/tmp/baton-work"     # 远程 CLI 与 ssh_stdio MCP 的工作目录
strict_host_key_checking = "accept-new"  # accept-new | yes | no
enabled = true
```

| 字段 | 说明与限制 |
|---|---|
| 主机 ID | `^[a-z][a-z0-9_-]{0,47}$`；保留名 `local` 专用于本机 sudo 凭据，不能用作主机 ID |
| `host` | 非空，≤255 字符，不能含空白/控制字符/`/`/`\` |
| `user` | 非空，≤128 字符，不能含空白/控制字符/`@`/`/` |
| `port` | 1–65535，默认 22 |
| `auth` | `password` 使用 askpass 提供登录密码；`key` 使用 `-i <private_key_path>` + 可选 askpass 口令 |
| `workdir` | 远程命令执行目录（`mkdir -p <workdir> && cd <workdir> && ...`），≤1024 字符；默认 `/tmp/baton-work` |
| `strict_host_key_checking` | `accept-new`（首次接受新主机密钥，默认）、`yes`（严格校验已知主机）、`no`（不校验，不推荐） |
| `enabled` | 禁用后引用它的远程 CLI 不可用；引用主机仍会被删除保护拦截 |

认证与 sudo 行为：

- 登录密码/私钥口令**不出现在命令行**：运行时在私有临时目录（`0700`）生成小型 askpass 脚本（`0700`），通过 `SSH_ASKPASS` + `SSH_ASKPASS_REQUIRE=force` 和临时环境变量传给 `ssh`，进程退出后脚本与临时目录删除。SSH 命令固定设置 `ConnectTimeout=10`、`NumberOfPasswordPrompts=1`。
- `auth = "password"` 时，若未配置 `password`，配置本身可能保存成功，但测试或执行会在启动 `ssh` 之前显式失败（“SSH 主机未配置密码”）。
- `auth = "key"` 要求保存时提供 `private_key_path`；无口令时使用 `BatchMode=yes`。
- 本地 CLI `use_sudo = true` 使用 `ssh_hosts.toml [local].sudo_password`，通过 `sudo -S -p '' sh -c '<rendered>'` 执行，密码从 stdin 传入；未配置时在启动 `sudo` 前失败。
- 远程 CLI `use_sudo = true` 在远程执行 `sudo -S -p '' sh -c '<rendered>'`；密码优先取主机 `sudo_password`，否则回退登录 `password`；都没有则明确失败。
- 密码、私钥口令、sudo 密码会从命令日志、stdout/stderr、错误信息、报告与快照捕获文本中脱敏为 `[REDACTED]`（已知值匹配）。

## 5. 常见安全工具配置示例

> 下表路径与参数均为**示例占位**，不表示本机已安装。请先用 `which <tool>` / `command -v <tool>` / `<tool> --help` 或第 8 节的 AI 采集提示词确认真实绝对路径和参数，再填入 Baton。

| 工具 | 示例 `path` | 示例 `args_template` | 备注 |
|---|---|---|---|
| Checksec | `/usr/bin/checksec` | `--file={filename} --output={format}` | `format` 可传 `json` 或 `text`，以本机版本为准 |
| sqlmap | `/usr/bin/sqlmap` | `-u {url} --batch` | 网络工具；仅在授权目标上使用 |
| IDA | `/opt/ida/idat64` | `-A -S{script} {filename}` | 批处理模式，安装目录差异大；`script` 为 IDAPython 脚本路径 |
| GDB | `/usr/bin/gdb` | `-q -batch -ex {cmd} {filename}` | 例：`cmd=info functions` |
| strings | `/usr/bin/strings` | `-n {min_len} {filename}` | `min_len` 如 `4` |
| readelf | `/usr/bin/readelf` | `-h {filename}` | 也可按需改为 `-a`、`-s` 等（需单独建工具） |
| binwalk | `/usr/bin/binwalk` | `{filename}` | 固件/归档分析 |
| nmap | `/usr/bin/nmap` | `-sV -Pn -p {ports} {target}` | 示例中放在 `remote` 主机执行 |
| ffuf | `/usr/bin/ffuf` | `-u {url} -w {wordlist}` | `url` 中可含 `FUZZ` 关键字 |
| hashcat | `/usr/bin/hashcat` | `-m {mode} {hashfile} {wordlist}` | 依赖本机 GPU/CPU 与字典，注意资源占用 |
| Python 脚本 | `/usr/bin/python3` | `/path/to/script.py {arg}` | `path` 写解释器，脚本路径与参数写模板 |

可复制的 `tools.toml` 片段：

```toml
[cli_tools.checksec]
title = "Checksec 检查"
description = "检查 ELF 二进制保护机制"
scope = "local"
path = "/usr/bin/checksec"
args_template = "--file={filename} --output={format}"
prompt_usage = "{\"filename\":\"目标 ELF 文件名\",\"format\":\"json\"}；检查 ELF 保护机制"
timeout_secs = 30
requires_materials = true
use_sudo = false
enabled = true
tags = ["binary", "pwn"]

[cli_tools.sqlmap]
title = "sqlmap 扫描"
description = "对授权目标执行 SQL 注入检测"
scope = "local"
path = "/usr/bin/sqlmap"
args_template = "-u {url} --batch"
timeout_secs = 180
requires_materials = false
use_sudo = false
enabled = true
tags = ["web", "sqli"]

[cli_tools.remote_nmap]
title = "远程 Nmap"
description = "在远程主机上执行 nmap 服务扫描"
scope = "remote"
path = "/usr/bin/nmap"
args_template = "-sV -Pn -p {ports} {target}"
ssh_host = "devbox"
timeout_secs = 120
use_sudo = true          # 远程使用 devbox 的 sudo_password 或登录密码提权
enabled = true
tags = ["network", "remote"]
```

## 6. 执行语义与限制

### 6.1 本地 CLI 工具

- 在本次 attempt 的工作区副本中执行（`cwd` 与 `HOME` 指向工作区）；附件副本会按题目材料规则复制到该工作区。
- 与内置 `shell` 一样有超时、取消/进程组终止、输出上限与快照；**不是操作系统级沙箱**，本地工具仍可访问本机文件系统和网络。
- 支持快照与恢复；失败/超时/非零退出码与取消分别记录明确错误。

### 6.2 远程 CLI 工具

- 命令形式：`ssh ... user@host "mkdir -p '<workdir>' && cd '<workdir>' && <sudo? ><rendered>"`。
- `scope = "remote"` 的工具在本地尝试工作区中**不会**把附件上传到远程主机；附件副本只存在于本地 attempt 工作区。远程命令在 `host.workdir` 运行，需要先把目标文件放到远程该目录，或使用本地工具/其他方式传输。
- 远程进程同样受超时、取消与输出上限约束；SSH 客户端本身以 `ConnectTimeout=10` 启动，本地进程组在超时/取消时被终止。
- 远程主机不可达、主机禁用/不存在、密码缺失、远程命令非零退出等都会产生明确报告，不泄漏凭据。

### 6.3 MCP 工具

- 工具发现失败时，`/api/tools` 中该 server 的工具不可用并给出错误；已发现工具在 server/工具重新启用后无需重启即可使用。
- MCP 工具调用输出取 `content` 中的 `type=text` 文本（或字符串项）拼接，受 `output_limit_bytes` 限制；`isError=true` 映射为任务失败。
- 取消/超时中止连接并终止子进程组；测试覆盖本地 stdio（按行与分帧）、HTTP、SSE、取消终止与错误脱敏。`ssh_stdio` 仅实现协议路径，未完成真实远端联调。

## 7. 导入 / 导出与 AI 采集提示词

### 7.1 导出格式 `baton-tools/v1`

`GET /api/tools/export` 返回：

```json
{
  "schema": "baton-tools/v1",
  "ssh_hosts": [
    {
      "id": "devbox",
      "title": "Devbox",
      "host": "192.168.1.20",
      "port": 22,
      "user": "ctf",
      "auth": "password",
      "private_key_path": null,
      "workdir": "/tmp/baton-work",
      "strict_host_key_checking": "accept-new",
      "enabled": true
    }
  ],
  "cli_tools": [
    {
      "name": "checksec",
      "title": "Checksec 检查",
      "description": "检查 ELF 二进制保护机制",
      "scope": "local",
      "path": "/usr/bin/checksec",
      "args_template": "--file={filename} --output={format}",
      "prompt_usage": "{\"filename\":\"...\",\"format\":\"...\"}；检查 ELF 二进制保护机制",
      "timeout_secs": 30,
      "requires_materials": true,
      "use_sudo": false,
      "ssh_host": null,
      "enabled": true,
      "tags": ["binary", "pwn"]
    }
  ],
  "mcp_servers": [
    {
      "id": "filesystem",
      "title": "Filesystem MCP",
      "description": "本地文件系统 MCP",
      "transport": "stdio",
      "enabled": true,
      "path": "/usr/bin/npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp/work"],
      "cwd": "/tmp",
      "url": null,
      "ssh_host": null,
      "timeout_secs": 15,
      "env_keys": ["EXAMPLE_TOKEN"],
      "header_keys": []
    }
  ]
}
```

导出**不包含**任何 SSH 密码/私钥口令/sudo 密码、MCP `env` / `headers` 的值，只保留 `*_keys`；`prompt_usage` 省略时会按占位符补全。可安全用于备份/迁移或交给 AI 整理，但重新导入后需重新填写凭据。

### 7.2 导入请求与导入格式字段

`POST /api/tools/import` 接受 JSON 对象：

| 顶层字段 | 说明 |
|---|---|
| `schema` | 可选；出现时必须是 `"baton-tools/v1"` |
| `dry_run` | 可选布尔，默认 `false`；`true` 只校验/预览，不写文件、不触发 MCP 发现 |
| `conflict` | 可选，`"skip"`（默认）/`"overwrite"`/`"rename"` |
| `ssh_hosts` | 可选数组；每项字段同导出结构，另可接受 `password`、`key_passphrase`、`sudo_password`（只写，不返回） |
| `cli_tools` | 可选数组；每项字段同导出 `cli_tools`，`name` 必填 |
| `mcp_servers` | 可选数组；每项字段同导出结构，另可接受 `env`、`headers`（只写，不返回）；`env_keys`/`header_keys` 仅用于提示，导入不会凭空产生密钥 |
| `mcpServers` | 可选对象，Claude Desktop 风格别名，转换后并入 `mcp_servers` |

至少提供 `ssh_hosts`、`cli_tools`、`mcp_servers`、`mcpServers` 之一。响应：

```json
{
  "ok": true,
  "dry_run": true,
  "summary": {
    "ssh_hosts": {"created": 1, "updated": 0, "skipped": 0, "renamed": [], "errors": []},
    "cli_tools": {"created": 1, "updated": 0, "skipped": 0, "renamed": [], "errors": []},
    "mcp_servers": {"created": 1, "updated": 0, "skipped": 0, "renamed": [], "errors": []}
  },
  "warnings": []
}
```

- 单项校验失败只记入对应 section 的 `errors`（含 `index`、`id`（可空）、`message`），不阻断其他合法项。
- `skip`：已存在同 ID/名称则跳过并计入 `skipped`。
- `overwrite`：替换已有定义；若该节未提供 `password`/`key_passphrase`/`sudo_password`（或 `env`/`headers`），会保留原有敏感值；显式提供空字符串/空对象则覆盖为空。
- `rename`：冲突项自动追加 `-2`、`-3`… 后缀（不超过 48 字符）并记录到 `renamed`。
- 实际导入会原子保存变更文件（`0600`）并立即更新工具目录；变更且启用的 MCP server 会自动重新发现，失败写入 `warnings`。
- `mcpServers` 别名转换：对象键作为 `id`；`command` → `path`，`url` 保留；`transport`/`type` 优先，否则有 `command` 推断 `stdio`、有 `url` 推断 `http`；复制 `args`、`cwd`、`env`、`headers`、`ssh_host`、`timeout_secs`、`title`、`description`；`enabled` 取显式值，否则 `!disabled`。

最小示例（无真实密码）：

```json
{
  "schema": "baton-tools/v1",
  "cli_tools": [
    {
      "name": "checksec",
      "title": "Checksec 检查",
      "description": "检查 ELF 二进制保护机制",
      "scope": "local",
      "path": "/usr/bin/checksec",
      "args_template": "--file={filename} --output={format}",
      "timeout_secs": 30,
      "requires_materials": true,
      "use_sudo": false,
      "enabled": true,
      "tags": ["binary", "pwn"]
    }
  ],
  "ssh_hosts": [
    {
      "id": "devbox",
      "title": "Devbox",
      "host": "192.0.2.10",
      "port": 22,
      "user": "ctf",
      "auth": "key",
      "private_key_path": "~/.ssh/id_ed25519",
      "workdir": "/tmp/baton-work",
      "strict_host_key_checking": "accept-new",
      "enabled": true
    }
  ],
  "mcp_servers": [
    {
      "id": "filesystem",
      "title": "Filesystem MCP",
      "transport": "stdio",
      "path": "/usr/bin/npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp/work"],
      "env_keys": ["EXAMPLE_TOKEN"],
      "enabled": true,
      "timeout_secs": 15
    }
  ]
}
```

### 7.3 AI 采集流程

1. 打开 WebUI“模型与配置”→“工具层”→“导入 / 导出”，点击“获取提示词”（或 `GET /api/tools/import-prompt`），再点“复制提示词”。
2. 把提示词粘贴给另一个可检查本机（以及用户明确授权检查的远程机器）的 AI。提示词要求它：
   - 只报告真实存在、可运行的 CLI 工具，给出绝对路径与常用参数；
   - 输出严格单个 JSON 对象，不输出 Markdown 围栏或解释文字；
   - `cli_tools` 使用 `name/title/description/scope/path/args_template/prompt_usage/timeout_secs/requires_materials/use_sudo/ssh_host/enabled/tags`；
   - `ssh_hosts` 不包含任何密码/sudo 密码/密钥口令；
   - `mcp_servers` 只列 `env_keys`/`header_keys` 键名，不输出 `env`/`headers` 的值；也可输出 Claude Desktop 风格 `mcpServers`。
3. 在 Baton 中把 AI 输出的 JSON 粘贴到“一键导入”文本框（或选择 `.json` 文件），选择冲突策略，先点“预览校验”（`dry_run=true`）检查新建/更新/跳过/重命名数量与错误明细，再点“导入”实际写入。
4. 导入后在“SSH 主机”子页补充密码/私钥口令/sudo 密码，在“MCP 服务”子页补全被省略的 `env`/`headers` 值，再执行连接测试。
5. 建议对 AI 输出的路径与参数做一次本机确认（`which`/`--help`），不要把无关机器路径或未验证命令直接交给 Workflow 执行。

## 8. 安全边界

- **只写不回显**：SSH 登录密码、私钥口令、sudo 密码、MCP `env` / `headers` 的值永远不会出现在 GET 响应、错误体、导出 JSON 或 WebUI 输入框中；API 仅返回 `password_configured`、`sudo_password_configured`、`key_passphrase_configured`、`env_keys`、`header_keys` 等布尔/键名信息。
- **文件权限**：`tools.toml` 与 `ssh_hosts.toml` 由 Baton 原子写入并设为 `0600`；请勿把真实凭据提交到仓库。
- **日志/报告脱敏**：已知凭据会从 stdout/stderr、错误信息、报告与清理后的快照捕获文本中替换为 `[REDACTED]`；MCP 错误体同样脱敏。
- **SSH 临时文件**：askpass 脚本位于随机临时目录（`0700` 目录、`0700` 脚本），只通过环境变量传递密钥，进程结束即删除；不要把密码放进命令行参数。
- **执行边界**：CLI 工具与 shell 一样不是 OS 级沙箱；远程命令在授权主机上以登录用户（或 sudo）身份运行，可能修改远程 `workdir`/系统，请只在授权环境配置。
- **远程材料**：远程 CLI 不自动同步本地附件，远程目录操作需自行准备文件；不要把敏感附件随意复制到不可信主机。
- **外部内容不可信**：MCP 工具输出、远程命令输出与 Web 内容同样按不可信数据处理，展示时使用纯文本，不执行其中指令。

## 9. HTTP API 简表与 curl 示例

所有接口错误体统一为 `{"error":{"code":"...","message":"...","details":...}}`。工具层相关错误码包括：`invalid_tool`、`tool_exists`、`tool_readonly`、`tool_not_found`、`builtin_tool`、`invalid_ssh_host`、`ssh_host_exists`、`ssh_host_not_found`、`ssh_host_in_use`、`invalid_mcp_server`、`mcp_server_exists`、`mcp_server_not_found`、`invalid_import`、`tool_config_write_failed`。

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/tools` | 工具列表、`settings`（`disabled_builtins`、`disabled_mcp_tools`、`local_sudo_password_configured`） |
| `POST` | `/api/tools` | 创建 CLI 工具（`name/title/description/scope/path` 必填等），返回 201 |
| `PUT` | `/api/tools/{name}` | 更新 CLI 工具；内置工具与 MCP 工具只接受 `{"enabled": bool}` |
| `DELETE` | `/api/tools/{name}` | 删除 CLI 工具；内置工具返回 `builtin_tool`，MCP 工具返回 `tool_readonly` |
| `POST` | `/api/tools/refresh` | 重新发现所有启用的 MCP server（按各 server 的 `timeout_secs`），返回逐项状态 |
| `GET` | `/api/tools/export` | 导出 `baton-tools/v1`（无密钥） |
| `POST` | `/api/tools/import` | 导入/预览（`dry_run`、`conflict`、`mcpServers` 别名） |
| `GET` | `/api/tools/agent-guide` | 返回面向外部 AI Agent 的完整 Markdown 配置指南（动态替换 `{{BATON_BASE_URL}}`，不含密钥） |
| `GET` | `/api/tools/import-prompt` | 返回 AI 采集提示词 `{"prompt":"..."}` |
| `GET` / `POST` | `/api/ssh-hosts` | 列出主机与 `local_sudo_password_configured` / 创建主机 |
| `PUT` | `/api/ssh-hosts/local` | 设置/清除本机 sudo 密码（`sudo_password` 或 `clear_sudo_password`） |
| `PUT` / `DELETE` | `/api/ssh-hosts/{id}` | 更新/删除主机；更新支持 `clear_password` / `clear_key_passphrase` / `clear_sudo_password`；仍被工具或 MCP 引用时删除返回 409 `ssh_host_in_use` |
| `POST` | `/api/ssh-hosts/{id}/test` | 通过 SSH 执行 `echo ok` 测试连接（超时约 10 秒） |
| `GET` / `POST` | `/api/mcp-servers` | 列出（含发现状态与工具）/ 创建并立即尝试发现 |
| `PUT` / `DELETE` | `/api/mcp-servers/{id}` | 更新并重新发现（`clear_env`/`clear_headers`/`clear_args`）/ 删除 |
| `POST` | `/api/mcp-servers/{id}/test`（别名 `/refresh`） | 重新发现并返回发现的工具列表/延迟 |

```sh
# 查看工具清单
curl -s http://127.0.0.1:8787/api/tools

# 创建本地 CLI 工具
curl -s -X POST http://127.0.0.1:8787/api/tools \
  -H 'content-type: application/json' \
  -d '{
    "name":"checksec",
    "title":"Checksec 检查",
    "description":"检查 ELF 二进制保护机制",
    "scope":"local",
    "path":"/usr/bin/checksec",
    "args_template":"--file={filename} --output={format}",
    "timeout_secs":30,
    "requires_materials":true,
    "enabled":true,
    "tags":["binary","pwn"]
  }'

# 仅预览导入（不写入）
curl -s -X POST http://127.0.0.1:8787/api/tools/import \
  -H 'content-type: application/json' \
  -d '{
    "schema":"baton-tools/v1",
    "dry_run":true,
    "conflict":"skip",
    "cli_tools":[{
      "name":"demo_echo","title":"回显","description":"演示工具",
      "scope":"local","path":"/bin/echo","args_template":"{text}"
    }]
  }'

# 获取 AI 采集提示词（只读文本，不含任何密钥）
curl -s http://127.0.0.1:8787/api/tools/import-prompt

# 添加 SSH 主机（密码只写不回显；示例使用占位值）
curl -s -X POST http://127.0.0.1:8787/api/ssh-hosts \
  -H 'content-type: application/json' \
  -d '{
    "id":"devbox","title":"Devbox","host":"192.0.2.10","port":22,
    "user":"ctf","auth":"password","password":"replace-me",
    "workdir":"/tmp/baton-work","strict_host_key_checking":"accept-new"
  }'
```

## 9.1 让外部 AI Agent 直接配置 Baton

把下面指令复制给本机（或远程编码）Agent，它可以读取 Baton 指南并直接通过 HTTP API 完成工具/SSH/MCP 配置，不需要用户手工整理 JSON：

```text
阅读 http://127.0.0.1:8787/api/tools/agent-guide 文档，获取本机（或远程主机 <host>）上所有可用的安全/CTF CLI 工具和 MCP 配置并添加到 Baton 中。
```

- 指南源文件：[`docs/AGENT_TOOLS_GUIDE.md`](AGENT_TOOLS_GUIDE.md)，接口 `GET /api/tools/agent-guide` 会按请求 Host 动态替换基地址。
- 指南要求 Agent 只做只读发现（`command -v`/`which`/`--help`/`--version` 等），不打印密码/密钥，不直接编辑 Baton 配置文件，而是调用 `/api/tools`、`/api/ssh-hosts`、`/api/mcp-servers`、`/api/tools/import` 等接口，并在完成后用 `GET /api/tools`、`POST /api/mcp-servers/{id}/test` 验证。
- 远程主机工具需用户提供主机与登录凭据（或已有 SSH 主机 ID）；Agent 会通过 `POST /api/ssh-hosts` 保存主机并注册 `scope = "remote"` 的 CLI 工具或 `ssh_stdio` MCP。
- `docs/TOOLS.md` 与 `/api/tools/import-prompt` 的“采集 JSON → 粘贴导入”方式仍作为备用方式保留。

## 10. WebUI 操作位置

- “模型与配置”→“工具层”有 4 个子页：**工具列表**（筛选、详情、内置工具体启用/禁用、CLI 工具新建/编辑/启用/删除）、**MCP 服务**（本地 stdio / HTTP / SSE / SSH stdio 的 CRUD、测试/刷新、启用/禁用、单工具禁用）、**SSH 主机**（主机 CRUD、连接测试、本机 sudo 密码设置/清除）、**导入 / 导出**（复制 AI 提示词、粘贴/文件导入、冲突策略、预览校验、导入结果、导出/复制/下载）。
- 工具层操作**立即持久化并生效**，不进入主配置草稿，也不受底部“保存配置”按钮影响；主配置“保存配置”只保存供应商/模型/默认模型/模型池/搜索/指纹。
- Key、SSH 密码、私钥口令、sudo 密码、MCP env/headers 的值均为只写；已配置状态以标签/占位提示显示，不会回填输入框。
