# Baton Lite — DeepSeek Harness 移植前置审计

- **审计日期**：2026-12-22
- **仓库**：`/home/sceace/ProJect/Baton`（分支 `master`，HEAD `d643f4e`）
- **本机 DSH**：`@deepseek-ai/dsh@0.3.0-rc.4`；安装根 `D = /home/sceace/.npm-global/lib/node_modules/@deepseek-ai/dsh`，依赖包根 `N = $D/node_modules/@deepseek-ai`
- **审计性质**：只读源码与本地安装文档审计；**未修改业务代码、配置、数据库、模型或测试**；未启动 Baton/DSH 服务；未执行真实赛题、网络探测或远程命令；未读取真实凭据或 `~/.dsh/.credentials.yaml`；未运行 `cargo build`/`cargo test`。本报告是唯一新增文件。
- **证据标记**：
  - `【源码】`：直接读到的 Baton 或 DSH 本机源码/安装包文档事实（带路径与行号）
  - `【文档】`：项目或官方文档描述（与源码分开标注）
  - `【推断】`：基于代码路径的判断，需要运行或另行验证
  - `【待确认】`：本轮无法从源码或离线资料确认的假设

---

## 1. 核心结论摘要

### 1.1 八个审计目标的直接回答

1. **哪些模块能脱离 Workflow 独立存在？**
   `probe`（确定性解析与可选模型分析）、`fingerprint`（`local` 模式或纯发布包加载/引用解析）、`dialogue`、`search`、`llm` 路由、`privacy`、`tools` 的 `ToolManager` 与 `tools::store`、`snapshots` 纯文件逻辑、`observer::detect` 纯检测函数、`config` 加载与解析均不依赖 Workflow。【源码】`src/lib.rs:13-35`、`src/fingerprint/mod.rs:160-222`、`src/dialogue/mod.rs:209-286`、`src/search/mod.rs:128-186`、`src/tools/mod.rs:248-390`、`src/observer/detect.rs:284-297`。

2. **哪些模块必须依赖 Engine 或 AppState？**
   `engine` 自身（`AppState`/`Runtime`/Coordinator/恢复逻辑）、`http` 全部 handler、`tools_api`、`config_api`、`config_profiles`、`main`/`demo` 强依赖 `Arc<AppState>`；`engine/actions` 与 `engine/rounds` 是 `AppState` 上的状态机实现。`executor`、`observer` 不直接依赖 `AppState`，但强依赖 `Store`。【源码】`src/engine/mod.rs:264-278`、`src/http.rs:61-208`、`src/tools_api.rs:10`、`src/executor/mod.rs:125-167`、`src/observer/mod.rs:71-82`。

3. **哪些模块必须依赖 `problem_id`/`task_id`/`attempt_id` 和数据库状态？**
   `engine`、`executor`（`run_attempt` 以三个 ID 加载上下文并回写 report/snapshot）、`observer`（按 problem 扫描报告并写候选）、`store` 的题目/KB 引用/历史读取方法，以及 `http` 的题目与 KB 引用路由。反例：`fingerprint`/`dialogue`/`search`/`probe`/`llm` 虽在输入类型中携带 `problem_id` 字段（`FingerprintInput`、`DialogueRequest`），模块本身**不读取该字段**，也不访问 Store。【源码】`src/types.rs:405-416`、`src/types.rs:530-538`、`src/dialogue/mod.rs:286-427`、`src/fingerprint/mod.rs:384-601`、`src/executor/mod.rs:191-221`、`src/observer/mod.rs:95-224`。

4. **哪些通用只读数据能力具备独立服务化条件？**
   最先可独立服务化的是：KB 发布包状态/校验（`release.rs` + `local.rs`，无 AppState/DB/网络/模型）、`resolve_reference` 历史引用解析（纯文件读取，但授权需调用方判定）、现有 SQLite 只读查询（`state_changes`、`kb_references`、`knowledge_revisions`、`knowledge_evidence`、`project_revisions`、`problems`、`reports` 摘要等，前提是新增**真正只读的 SQLite 连接**）、以及 `privacy.rs`/确定性 `probe` 纯函数。`tools` 的目录/可用性查询也可独立，但需传入配置快照。【源码】`src/fingerprint/release.rs:325-491,663-805`、`src/store.rs:4701-4784,4824-4873,4992-5083`、`src/tools/mod.rs:279-390,975-989`。

5. **现有模块中哪些功能已经由 DSH 原生提供？**
   轻度重叠：Cordis 插件/工具注册、profile/patch 配置、会话持久化与恢复、模型 provider/凭据/推理等级、上下文压缩、工具权限/沙箱/工作目录、headless、skill、MCP client。高度重叠：通用 Agent 工具循环（Bash/文件/Web/子代理）、工具 schema 注册与执行流水线、模型路由与配置视图。**不重叠**：Baton 的题目状态机、任务/attempt/report 账本、证据与知识修订、快照恢复、Observer 候选人工确认、KB V2 发布审批/撤回/固定引用、SharePolicy 与候选脱敏。【源码+DSH 文档】见 §2、§3、§11。

6. **哪些能力在取消独立运行模式后可能丢失？**
   若 DSH session 与 Baton State 不做双向同步，将失去（或只能事后从旧 SQLite 只读查看）：事务化轮次提交与 stale/幂等保证、人类暂停/停止与预算限额、任务去重/重试/迟到报告隔离、每 attempt 隔离工作区与原子快照恢复、Observer 候选去重/人工确认、State V2 事实/假设/排除与证据绑定、KB 固定版本引用审计（returned/prepared/presented/cited）与撤回策略、`state_changes` 审计历史、使用量与费用记录、M1/M2/EC 验收覆盖。详见 §10。

7. **最小移植涉及多少模块和代码改动？**
   若目标是“保留 Rust 代码与数据资产、只向 DSH 暴露只读数据能力”，最小改动是新增一个 stdio MCP 服务入口（可与现有 `baton` 同 crate/bin 的子命令）和 3 类只读支撑：① `Store` 新增不迁移、不 chmod、不建目录的只读打开路径；② `fingerprint` 暴露若干只读快照/元数据函数与公开类型（当前 `KbReleaseManifest`、`KbEntry` 等为私有）；③ 新增 MCP JSON-RPC 循环与工具 schema。现有业务模块基本不改动，不新增 Cargo 依赖。估算新增 500–900 行 Rust（含 6 个只读工具、错误映射、大小限制与测试），另加 DSH profile patch/skill 文档。若不做只读约束、直接复用 `AppState::start`/HTTP 服务，代码更少但初始化副作用与进程依赖不符合本轮边界。详见 §12。

8. **如何保留现有 Baton 的完整兼容性？**
   采用**纯增量**策略：不改 `src/lib.rs` 现有模块导出、不改 `Store::open`/schema 迁移、不改 `http::router` 既有路由、不改 `web/`、不改配置文件格式与 `Cargo.toml` 既有依赖。新增 MCP 入口作为独立子命令/模块，放在现有 `AppState` 启动链之外；KB 读取通过新公开函数或新二进制内部访问，不复用 `AppState::start`；测试写在独立集成测试文件，不触碰 `tests/common` 现有 harness。这样 `cargo build`/`cargo test`/M1/M2/旧库迁移/WebUI/HTTP API 均不受影响。详见 §11、§13。

### 1.2 推荐的最小方案（仅审计建议，本轮未实施）

```
DSH profile (headless/web)
  └─ @deepseek-ai/dsh-mcp-client (stdio, serverName: baton)
        └─ baton mcp-readonly --config <path> --data-dir <path>
              ├─ KB 只读文件解析（release.rs + local.rs）── 无 DB / 无网络
              ├─ 只读 SQLite 连接（新增 open_read_only）── 不改库 / 不迁移
              └─ JSON-RPC stdio 严格只写 stdout；日志全部走 stderr
```

- **不实现 `execute`、shell、SSH、远程探测、任意文件读取**；只暴露 KB 状态/发布元数据/文档元数据/历史引用/脱敏历史摘要等只读工具。
- DSH 侧使用现有 `dsh-mcp-client` 的 stdio 配置，不改 DSH 本体；Baton 的凭据与 `tools.toml`/`ssh_hosts.toml` 不进入 DSH 配置或会话日志。
- **进程内不调用 `AppState::start`、`Store::open`、`ensure_embedding_service`、`refresh_all_mcp`、`FingerprintService::test_connection`（除非明确仅 Local 且只做本地文件读取）**。

核心权衡：DSH 作为主 Agent 的会话/模型/上下文能力更强，但 Baton 的状态机、证据链与安全边界无法由 DSH 的通用会话日志自动替代。把“通用 Agent 循环”迁到 DSH，同时把“数据资产与治理”做成独立只读服务，是改动最小且可回退的路径；要把状态写回也交给 DSH，则必须先决定状态归属（§6.10、§15）。

---

## 2. DSH 实际能力核实

### 2.1 本机版本与 profile（已确认）

- `D/package.json:4`：`version: 0.3.0-rc.4`；`repository` 指向 `https://github.com/deepseek-ai/deepseek-harness`（`D/package.json:8-11`）。`N/cordis/package.json` 为 Cordis 4.2.1。【源码/安装包】本轮未联网核对 GitHub 仓库，以下均以本机安装包 `docs/`、各包 `README*.md` 与源码为准。
- 本机 profile：`~/.dsh/profiles/{desktop,headless,web}`。
  - `~/.dsh/profiles/headless/package.json:5-12`：bundles = `@deepseek-ai/dsh-base` + `@deepseek-ai/dsh-headless`，无树外依赖。
  - `~/.dsh/profiles/web/package.json:4-15`：bundles = `dsh-base` + `dsh-web-app` + `dshmarket@^1.88.4`。
  - 本机 `~/.dsh/profiles/headless/cordis.patch.yml` 存在用户覆盖：包含 `llm-pi-ai` provider 配置与 `credentials` 插件启用（`disabled: false`）；未配置 MCP server、未切换 session 持久化后端（未输出其中任何密钥，仅确认结构）。【源码】本次只读查看，未读取 `.credentials.yaml`。
  - 本机 `~/.dsh/sessions/` 为按 cwd 归一化的目录布局，与默认 JSONL 持久化一致（`~/.dsh/sessions/--home-sceace-ProJect-Baton--/...`）【源码】。运行 `dsh --profile headless --dump-config` 的只读输出确认 headless 默认组合包含 `dsh-session-persistence-jsonl`、`dsh-session-query-sqlite`、`dsh-session-projection`、`dsh-sandbox-local`、`dsh-sandbox-policy`、`dsh-permission-presets`、`dsh-tool-bash`、`dsh-tool-fs`、`dsh-tool-fs-search`、`dsh-skill`、`dsh-skill-filesystem`、`dsh-token-meter`、`dsh-compaction-basic`、`@deepseek-ai/dsh-mcp-resources` 等；`dsh-mcp-client` 不在默认组合中，需通过 patch 插入。

### 2.2 能力核实表

| 能力 | 状态 | 本机证据与说明 |
|---|---|---|
| Cordis 插件系统 | **已由当前安装版本支持** | `D/docs/cordis-primer.zh.md:9-13`（插件/上下文/inject/事件/可逆副作用）；`D/docs/cordis-tutorial/02-lifecycle-and-effects.zh.md:5-42`（`ctx.effect` 与 disposer）；`D/docs/cookbook/adding-a-tool.zh.md:9-39`（`defineTool` + `ctx.tools.register`，卸载自动注销）。 |
| Profile 与配置覆盖 | **已由当前安装版本支持** | profile = `package.json`（`dsh.profile.bundles`）+ `cordis.patch.yml`；`D/README.zh.md:30-39`；层顺序与整段 config 覆盖见 `D/docs/user/develop/basic/publish.zh.md:120-134`；`--patch`/`--dump-config` 见 `D/README.zh.md:11-28`；本机 `dsh --profile headless --dump-config` 可只读导出组合树。 |
| `@deepseek-ai/dsh-mcp-client` | **已由当前安装版本支持（stdio 与 Streamable HTTP）** | `N/dsh-mcp-client/README.zh.md:12,30-53`：每 server 一条配置；`transport: stdio`（`command/args/env/cwd`）或 `streamable-http`（`url/headers`）；工具名 `mcp__<serverName>__<rawName>`（`:84-92`）；字段表与默认值 `:55-72`；SDK 版本见 `N/dsh-mcp-client/package.json`（`@modelcontextprotocol/client@2.2.0`）。 |
| MCP stdio 支持 | **已由当前安装版本支持** | `N/dsh-mcp-client/README.zh.md:55-63,185-187`：stdio 先启动临时探测进程协商，再启动实际服务进程；继承环境经 `scrubbedParentEnv()` 清除匹配 `KEY|PASSWORD|SECRET|TOKEN` 的变量与 `DSH_*`，再合并显式 `env`。`args` 直接传参、不经 shell 插值（`N/dsh-mcp-client/src/index.ts:71-76`）。 |
| MCP 工具注册生命周期 | **已由当前安装版本支持** | `N/dsh-mcp-client/README.zh.md:94-118,173-179`：初始连接+发现后注册；列表通知刷新并原子交换世代；失败保留上一世代；断线指数退避重连（500ms→30s，最多 10 次），耗尽后注销工具；dispose 停止重连/关闭传输/等待清理后注销；配置编辑原地重载。支持 `toolLoading: on-demand` 与 `mcp__<server>__load_tools`（`:106-109`）。 |
| Session 持久化与恢复 | **默认 JSONL：当前安装版本支持；SQLite provider：依赖额外插件/显式配置** | `N/dsh-base/cordis.patch.yml:142-145` 默认 `dsh-session-persistence-jsonl`；`N/dsh-session-persistence-jsonl/README.zh.md:12,36-50`（磁盘布局/撕裂尾处理/不重写已提交事件）；`N/dsh-headless/README.zh.md:75-79`（`--session-id` 恢复、校验 cwd/preset/归属）。SQLite provider 已随包安装（`N/dsh-session-persistence-sqlite/README.zh.md:12,32-47`），但需禁用 JSONL 并挂载；首次打开会导入 JSONL、迁移、写 WAL/派生表（`:59-105`），不适合当作完全只读旧库入口。 |
| 原生模型管理 | **已由当前安装版本支持** | `N/dsh-llm-pi-ai/README.zh.md:12,28-38,40-97`：多 provider、OpenAI/Anthropic/Gemini 协议、`apiKeyEnv` 引用、模型列表/发现、推理等级、重试/兼容参数、热更新；`N/dsh-llm-deepseek/README.zh.md` 与 `N/dsh-base/cordis.patch.yml:569-576`；默认模型见 `N/dsh-base/cordis.patch.yml:90-94`。 |
| 原生上下文管理 | **已由当前安装版本支持** | `N/dsh-base/cordis.patch.yml:373,376,456,465` 默认挂载 token-meter/compaction-basic/tool-result-pruner/image-offload；`N/dsh-compaction-basic/README.zh.md:12,28-56`（自动压缩、溢出重试、`/compact`、先修剪工具输出）；`N/dsh-token-meter/README.zh.md:12,36-68`（回放日志确定性计量、无模型调用）。 |
| 原生工具权限管理 | **核心权限已支持；Auto review 等为额外/实验组合** | `D/docs/subsystems/approval.zh.md:5,21-46`（`ctx.approval`，仅 `allowed-once` 放行，fail-closed）；`D/docs/subsystems/sandbox.zh.md:5,11-43`（`read-only|workspace-write|danger-full-access`，Linux bwrap/Landlock 等）；`D/docs/subsystems/permission-presets.zh.md:5,45-77`；工具级 `ctx.tools.restrict`/`guard` 与 `tools/pre-execute` 见 `D/docs/subsystems/tools.zh.md:238-258,545-560,839,879,971`。 |
| 工作目录隔离 | **会话 cwd + 写入沙箱已支持；worktree/多执行主机依赖额外/实验插件** | `N/dsh-working-directory/README.zh.md`（cwd 可回放、`workspace-root/change`）；`N/dsh-fs-local/README.zh.md`（`cwd` 非约束边界）；`N/dsh-fs-sandbox/README.zh.md`（写操作围栏；**读取不受限**）；`N/dsh-base/cordis.patch.yml:563-566` 默认 fs-sandbox；`N/dsh-experimental-worktree/README.zh.md:12,28-47` 与 `N/dsh-exec-host/README.zh.md:12,28-41` 为额外/实验组合。 |
| Headless 模式 | **已由当前安装版本支持** | `N/dsh-headless/README.zh.md:12,28-51,75-79,90-92`：`dsh --profile headless "task"`，无服务器/端口，单任务后退出；`--session-id`、`--json` NDJSON、`--permission-mode`、`--approval-policy`、`--add-dir`；随附 profile 默认禁用托管凭据存储（`:53-73`），可用 patch 重新启用（本机 headless patch 已启用 credentials）。 |
| Skill 支持 | **已由当前安装版本支持** | base 默认挂载 `dsh-skill` + `dsh-skill-filesystem` + `dsh-tool-skill`（`N/dsh-base/cordis.patch.yml:328-335`）；格式 `<name>/SKILL.md` 或平铺 `<name>.md`，frontmatter 必填 name/description，不支持嵌套递归（`N/dsh-skill-filesystem/README.zh.md:12,34-42,148`）；发现根与优先级见 `:44-56`。 |
| 凭据管理与输出脱敏 | **凭据 seam/本地存储已支持；输出脱敏按组件可插拔，不是全局开关** | `N/dsh-credentials/README.zh.md:12`、`N/dsh-credentials-local/README.zh.md:12,42-67,82-115`（`.credentials.yaml`、优先级、`describe` 仅返回脱敏信息；同 UID 可读该文件，无法向 agent 隔离）；MCP 模板解析值的诊断/错误替换 `[redacted]` 见 `N/dsh-mcp-client/README.zh.md:111-125`；settings 读取脱敏见 `D/docs/subsystems/settings.zh.md:73,92,110-144`；telemetry 是脱敏 waterfall、无监听器默认原样导出（`D/docs/subsystems/session-telemetry.zh.md:142-144,187-202`）；**成功工具结果与权威会话日志默认保留原文**（MCP README `:118`）。 |

### 2.3 与 Baton 配置/模型能力的重叠结论

- **已由 DSH 原生覆盖、无需重写**：provider/model 配置与目录发现、API key 环境变量引用与本地凭据存储、模型级推理强度、重试策略、模型请求超时/兼容字段、profile 持久化、模型默认值、凭据写后不读与 UI 脱敏、MCP 客户端与工具注册、工具调用权限/审批、会话持久化与恢复、上下文压缩、skill 目录、headless 运行。证据见 §2.2 表。
- **仅部分重叠**：工具目录/校验（DSH `defineTool`/`ctx.tools` 管 schema 校验与执行流水线，但 Baton `TaskKind`/`input`/`requirements` 契约不同）；搜索（DSH `web_search/web_fetch`，但 Baton 有自身 provider 合并/预算计数）；对话（DSH subagent/多轮会话可咨询模型，但没有 Baton 的两阶段 organizer+reasoning 结构化结果与失败环节语义）；快照/隔离（DSH 沙箱/worktree 管进程与写入边界，但没有 Baton 的原子快照、恢复与跨题路径校验）。
- **DSH 不提供**：Baton 的题目/KB 引用/知识修订/证据关系/候选人工确认/状态投影与审计事件模型。
- **重要边界**：本机 DSH 只能作为 **MCP client** 挂载外部服务器（`N` 下除 `@deepseek-ai/dsh-cua-mcp` 外未发现通用 MCP server 包）；若 Baton 以“插件”接入，原生方式是 Cordis 插件（TS/JS）；若坚持保留 Rust 实现，最低成本是 **Baton 作为外部 stdio MCP server** 被 `dsh-mcp-client` 挂载，而非把 Rust 代码装进 Cordis。

---

## 3. Baton 模块依赖分析

> 行号基于当前工作区源码。`AppState`/`Database`/`Coordinator`/`Workflow` 列中的“否”表示模块代码不直接导入或调用对应类型；“间接”表示由上层调度但自身不依赖。复用成本为综合代码耦合、公共可见性、运行时依赖后的判断。

### 3.1 `src/workflow/`（含 `mod.rs`、`llm.rs`、`mock.rs`、`validate.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 唯一业务决策抽象：`Planner` trait；`MockPlanner` 离线演示；`LlmPlanner` 每轮构造一次新请求，读取 `DecisionContext` 并输出严格校验的 `PlanOutput`；`validate.rs` 校验计划 JSON、任务/工具/输入/证据引用。【源码】`src/workflow/mod.rs:3-14,151-156`、`src/workflow/llm.rs:1-14,308-336`、`src/workflow/validate.rs:38-78`。 |
| 入口 | `Planner::decide(&DecisionContext) -> Result<PlanResult, PlannerError>`（`src/workflow/mod.rs:151-156`）；`planner_from_config`（`:236`）、`planner_from_app_config_with_tools`（`:276-309`）；`LlmPlanner::with_router/with_tools/with_share_policy`（`src/workflow/llm.rs:191-240`）。 |
| 初始化 | `WorkflowConfig` 或 `AppConfig` + 可选 `Arc<ModelRouter>` + `ToolManager`；`planner_from_config` 在非 mock/real 分支会构造 `ToolManager::from_config` 读取 `tools.toml`/`ssh_hosts.toml`。【源码】`src/workflow/mod.rs:236-309`、`src/tools/mod.rs:279-293`。 |
| AppState | 否（模块不依赖 `AppState`）。 |
| Database | 否（不直接访问 `Store`；但输入 `DecisionContext` 由 Engine 从 DB/blob 构建，`src/engine/rounds.rs:1514-1728`）。 |
| Coordinator | 否（由 Engine 的 `run_round` 调用，`src/engine/rounds.rs:681`）。 |
| Workflow | 模块自身即 W 层；无自依赖。 |
| Config | `WorkflowConfig`（mode/base_url/api_key/model/timeout/费用/mock 费用）、`SharePolicy`（经 `with_share_policy`）、工具可用性 `ToolAvailability`；模型路由经 `ModelRouter` 使用统一 providers/models/pools/roles。【源码】`src/config.rs:48-106,2313-2450`、`src/workflow/llm.rs:181-240`。 |
| 生命周期 | 无后台线程/子进程；每次 `decide` 是一次独立模型请求（`src/workflow/llm.rs:3-8`）；hedge/重试由 `ModelRouter` 内部任务承担。 |
| 副作用 | `LlmPlanner` 发起外部 HTTP 模型调用（可产生费用），无文件/DB 写入；输出经 `privacy::sanitize_text`/SharePolicy 二次脱敏（`src/workflow/llm.rs:22,466-483,1340-1342`）。 |
| 独立性 | 可用 `DecisionContext` + mock planner 无 AppState/DB 测试；`validate.rs` 为纯函数。`LlmPlanner` 可用本地 mock HTTP 测试（`src/workflow/llm.rs:2925+` 等单测）。 |
| 复用成本 | **中**（若 DSH 接管 Agent 循环，`Planner` trait 与 `DecisionContext`/`PlanOutput`/`validate.rs` 协议仍是 Baton 的决策契约，不宜直接丢弃）。 |

### 3.2 `src/engine/`（`mod.rs`、`actions.rs`、`rounds.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | `AppState` 装配与生命周期；`.baton.lock`；启动恢复；Coordinator tick（状态转换、派发 round/attempt、等待/暂停/停止/预算）；Observer loop；问题/材料/消息/控制/候选/知识/重试/快照恢复等写操作；单轮决策上下文构建、事务提交、失败重试、历史报告指纹回填。【源码】`src/engine/mod.rs:264-395,593-688,869-1389`、`src/engine/actions.rs`、`src/engine/rounds.rs:439-732,1786-2266`。 |
| 入口 | `AppState::start(config, planner)`（`src/engine/mod.rs:281`）、`shutdown`（`:400`）、`ensure_embedding_service`（`:481`）；`actions.rs` 中 `create_problem`（`805`）、`upload_materials`（`924`）、`post_message`（`1561`）、`update_target`（`1772`）、`control`（`1965`）、`decide_candidate`（`2492`）、`verify_knowledge`（`2615`）、`retry_task`（`2788`）、`restore_snapshot`（`2955`）、`snapshot_detail`（`3199`）；`rounds::run_round`（`src/engine/rounds.rs:439`）。 |
| 初始化 | `AppConfig` + 可选自定义 `Planner`；构造 `ConfigRuntime`、`Store`、`ToolManager`、planner、`FingerprintService`、`SearchService`、`DialogueService`、`Executor`、`ObserverService`、`Runtime`。【源码】`src/engine/mod.rs:281-357`。 |
| AppState | **强依赖**（自身定义 `AppState`，`src/engine/mod.rs:264-278`）。 |
| Database | **强依赖**（`Store::open`、48 处 `self.store`/`state.store` 调用；事务提交轮次/报告/事件）。 |
| Coordinator | **强依赖**（`coordinator_loop`/`coordinator_tick`/`start_round`/`spawn_attempt`）。 |
| Workflow | **强依赖**（`state.planner.decide`，`src/engine/rounds.rs:681`；Planner 类型来自 `workflow`）。 |
| Config | `AppConfig` 全部字段及 `ConfigRuntime` 实时快照：工作流/指纹/搜索/对话/probe/embedding、limits、max_workers/max_tasks_per_round/max_rounds_per_problem、report_batch_wait_ms、event_retention、shell/output 限制、private markers、faults。 |
| 生命周期 | 后台任务：Observer loop（2s/通知，`src/engine/mod.rs:648-667`）、Coordinator loop（500ms/通知，`:669-688`）、启动历史指纹回填（`:386-395`）、round worker（`:1308`）、attempt worker（`:1344`）、SSE 流任务（`src/http.rs:961`）；`main` 在启动后调用 `ensure_embedding_service` 可能拉起 Python 子进程（`src/main.rs:117-120`）。 |
| 副作用 | 建目录、chmod 0700/0600、WAL/SQLite 迁移、获取 `.baton.lock`、启动 MCP discovery（可能起子进程/发网络）、启动时恢复写入 interrupted report/status/event、删 snapshot 临时/孤儿目录、Observer/Coordinator/backfill 写库、上传写 blob 与执行文件恢复、模型/网络/SSH/MCP 子进程调用。【源码】`src/engine/mod.rs:285-395,593-646`、`src/engine/actions.rs:830-916,1122-1286`。 |
| 独立性 | 无 AppState/DB 不可运行；仅 `build_capabilities`（`:541`）、`limit_info` 等小函数可拆测。 |
| 复用成本 | **高**（核心状态机；包含全部一致性/恢复/审计不变量，若整体移植到 DSH 需重建大量行为且破坏现有验收）。 |

### 3.3 `src/executor/`（`mod.rs`、`tasks.rs`、`prepare.rs`、`shell.rs`、`inspect.rs`、`log.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 执行已领取 attempt：加载上下文、创建/清理隔离工作区、按材料版本复制只读 blob、执行 10 类任务（text_analysis/inspect/shell/search/fingerprint/dialogue/model_probe/remote_probe/read_evidence/custom）、写 attempt log、原子快照、唯一一次 `finalize_attempt`。【源码】`src/executor/mod.rs:125-251`、`src/executor/tasks.rs:123-198`、`src/types.rs:578-601`。 |
| 入口 | `Executor::new`（`src/executor/mod.rs:142`）、`run_attempt(problem_id, task_id, attempt_id, cancel)`（`:191`）、`execute_task(&mut TaskExec)`（`src/executor/tasks.rs:123`）；`snapshots` 入口 `write_attempt_snapshot`（`src/snapshots/mod.rs:330`）、`validate_snapshot`（`:765`）、`restore_into_workspace`（`:989`）。 |
| 初始化 | `Arc<Store>`、`Arc<AppConfig>`、`Arc<SearchService>`、`Arc<DialogueService>`、`Arc<FingerprintService>`，可选 `ToolManager`、`ModelRouter`；`Executor::new` 自身构造一次 `ToolManager::from_config`（`src/executor/mod.rs:149`），AppState 随后用共享实例替换（`src/engine/mod.rs:328`）。 |
| AppState | 否（不导入 `AppState`）；由 Engine 调度。 |
| Database | **强依赖**（`load_attempt_context`、`set_attempt_material_versions`、`finalize_attempt` 及 `TaskExec.store` 的预算/证据读取；`src/executor/mod.rs:191-206,474-492,786`、`src/executor/tasks.rs:42-70`）。 |
| Coordinator | 否（Coordinator 仅 spawn；自身不依赖）。 |
| Workflow | 否（不依赖 planner；但 `Run`/`Report` 类型来自 `types`）。 |
| Config | `AppConfig`：`global_private_markers`、`faults`、shell timeout/output limit、probe 配置、workflow mode（探索调用判断）、工具/模型角色配置；支持 live config 热更新（`src/executor/mod.rs:129-137,169-172`）。 |
| 生命周期 | `run_attempt` 为 async；shell/CLI/SSH/MCP 启动子进程并按取消 token/超时杀进程组（`src/executor/shell.rs:252-398`、`src/executor/prepare.rs`）；无长期后台线程。 |
| 副作用 | 工作区文件创建/清空/复制、attempt.log 写入、快照目录与 manifest 写入、执行 shell/本地 CLI/SSH/MCP 子进程、搜索/指纹/对话/模型/远程 HTTP 探测网络请求、写 SQLite（材料版本、finalize、usage）。隔离细节：路径规范化、拒绝绝对路径/`..`/符号链接/越界（`src/executor/prepare.rs:45-135,231-263`）；shell 清空环境（`src/executor/shell.rs:264-298`）。 |
| 独立性 | 无 Store/DB 不能运行完整 `run_attempt`；`inspect` 字符串提取、`shell` 执行函数、`prepare` 路径检查可在 tempdir/无 DB 下测，但多数为 `pub(crate)`（`src/executor/mod.rs:32-37`）。 |
| 复用成本 | **中高**（任务 handler 与 Baton attempt/snapshot 协议强耦合；若只保留特定能力，应拆出纯执行器而不是搬整个模块）。 |

### 3.4 `src/observer/`（`mod.rs`、`detect.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 独立读取报告/日志，检测 flag 形态候选、写入候选并去重来源；人工确认/排除由 Store/Engine 处理；不自动提交、不自动确认。`detect.rs` 是纯检测工具。【源码】`src/observer/mod.rs:1-18,95-224`、`src/observer/detect.rs:1-10,284-297`。 |
| 入口 | `ObserverService::new(Arc<Store>)`（`src/observer/mod.rs:77`）、`process_pending`（`:95`）、`ingest_candidate_event`（`:170`）；`detect_candidates_in_text`/`detect_candidate_values`/`scan_log_candidates`（`src/observer/detect.rs:284-297`）。 |
| 初始化 | 仅 `Arc<Store>`（`src/observer/mod.rs:77-82`）；无 AppState/Config。 |
| AppState | 否。 |
| Database | **强依赖（读写）**：`list_observer_pending_reports`、`ingest_candidates`、`mark_observer_processed`、`validate_candidate_event_refs`（`src/observer/mod.rs:105-111,191-223`、`src/store.rs:5536,5696,5751,5772`）。 |
| Coordinator | 否（Engine 启动 `observer_loop` 每 2s/通知调用，`src/engine/mod.rs:648-667`）。 |
| Workflow | 否。 |
| Config | 无独立配置对象；从报告/attempt log/SQLite 读取。 |
| 生命周期 | 自身无后台线程；`scan_lock` 串行化并发扫描（`src/observer/mod.rs:71-96`）；生产循环由 Engine spawn。 |
| 副作用 | 写 SQLite 候选/事件/处理标记；读取 attempt log 文件（安全 path join、拒绝 symlink/越界、4MB/20000 行上限，`src/observer/mod.rs:521-546`、`src/observer/detect.rs:17-24`）。 |
| 独立性 | `detect.rs` 纯函数可完全离线只读测试；`ObserverService` 需临时 Store（`src/observer/tests.rs:177-179`）。 |
| 复用成本 | 检测逻辑**低**；服务层**中**（写库且依赖 reports/tasks/candidates 表结构）。 |

### 3.5 `src/tools/`（`mod.rs`、`store.rs`、`ssh.rs`、`mcp.rs`）与 `src/tools_api.rs`

| 项目 | 描述 |
|---|---|
| 功能 | `ToolManager` 是工具注册表/目录/校验/命令渲染/可用性中心（9 个内置工具 + CLI 工具 + MCP 工具）；`store.rs` 管 `tools.toml`/`ssh_hosts.toml` 配置模型与 0600 原子写；`ssh.rs`/`mcp.rs` 是 SSH 与最小 MCP 客户端实现。**注意：`ToolManager` 不负责执行**，执行在 `executor::tasks`。【源码】`src/tools/mod.rs:1-18,53-63,248-390`、`src/executor/tasks.rs:123-198`。 |
| 入口 | `ToolManager::new/builtin/from_config/from_layer/reconfigure`（`src/tools/mod.rs:259,274,279,297,312`）、`specs/enabled_specs/find_by_name/resolve_tool/get`（`:490-565`）、`prompt_catalog/route_table/validate_input/validate_tool_input/render_command/status_views`（`:569,584,694,935,954,975`）；`load_tool_layer_at/load_ssh_hosts_at`（`src/tools/store.rs:730,795`）、`save_*_at`（`:890,895`）；`mcp::discover_tools/call_tool`（`src/tools/mcp.rs:181,197`）。`tools_api.rs` 是 Axum handler 层（全部 `State<Arc<AppState>>`，`src/tools_api.rs:10,194-1225`）。 |
| 初始化 | `ToolManager::from_config(&AppConfig)` 仅用配置推导文件路径并读取两个 TOML；不写盘、不建目录、不迁移。【源码】`src/tools/mod.rs:279-293`、`src/tools/store.rs:299-308,730-833`。`from_layer(layer, hosts)` 纯内存构造。 |
| AppState | `ToolManager`/`store`/`ssh`/`mcp`：**否**；`tools_api`：**强依赖**（全部 handler）。 |
| Database | 全部**否**（不访问 Store）。 |
| Coordinator | 否。 |
| Workflow | 否（Workflow 通过 `ToolManager` 读取目录和校验输入，反向依赖由 planner 持有）。 |
| Config | `ToolManager` 用 `AppConfig` 仅推导 `tools.toml`/`ssh_hosts.toml` 路径（`BATON_TOOLS_CONFIG`/`BATON_SSH_HOSTS_CONFIG` 可覆盖）；`tools_api` 使用 `AppState.config_runtime` 与 `AppConfig.output_limit_bytes`；`ToolSettings`、`ToolLayerConfig`、`SshHostsConfig` 结构见 `src/tools/store.rs:127-267`。 |
| 生命周期 | `ToolManager` 无后台；`discover_server/refresh_all_mcp` async 时启动 MCP stdio/ssh 子进程或 HTTP 请求（`src/tools/mcp.rs:388-504`）；`tools_api::test_ssh_host` 启动 ssh 子进程，`test_mcp_server`/`refresh_tools` 触发 MCP discovery（`src/tools_api.rs:462,774,1190`）。 |
| 副作用 | `from_config` 只读；`save_layer/save_hosts` 写 0600 原子文件（`src/tools/store.rs:844-897`）；`ssh.rs` 创建 0700 临时 askpass 脚本并通过环境/stdin 传密码、Drop 清理（`src/tools/ssh.rs:50-82,141-231`）；`mcp.rs` 清空本地 stdio 环境后注入白名单及配置 env（`src/tools/mcp.rs:33-67`），收集 env/header/SSH 秘密并对错误/输出 redact（`:153-177,224-228,812,844`）；`tools_api` 写 `tools.toml`/`ssh_hosts.toml`、执行 `echo ok` SSH 测试、刷新 MCP、导入/导出工具配置。 |
| 独立性 | `ToolManager` 的目录/校验/渲染与 CLI 配置读写可完全离线只读测试（`from_layer`/`builtin` 纯内存，`src/tools/mod.rs:2272+`）；`tools_api` 无 AppState 不可运行。 |
| 复用成本 | `ToolManager`/`store` 校验核心 **低-中**；执行语义（shell/SSH/MCP/快照/日志）**高**；`tools_api` **高**（HTTP 与业务逻辑混杂，且强绑定 AppState）。 |

**敏感结构备注**：【源码】`SshHostConfig` 的 `password`/`key_passphrase`/`sudo_password`、`LocalSudoConfig.sudo_password`、`McpServerConfig.env/headers` 均为敏感字段（`src/tools/store.rs:164-243`）；`tools.toml`/`ssh_hosts.toml` 以 0600 权限明文保存（`:844-897`）；HTTP GET/导出只返回 `*_configured` 或键名（`src/tools_api.rs:515-531,938-941,1225-1295`）。**【推断】**这些结构体派生 `Debug` 且无自定义脱敏，若直接 `{:?}` 日志可能泄露，应避免在任何新插件/MCP 响应中序列化这些结构。

### 3.6 `src/probe/`（`mod.rs`、`model.rs`、`parsers.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 确定性材料分类/元数据提取（扩展名+magic、text/ELF/ZIP/PDF/image 等，未知字段保留为 unknown，不解压/不执行）；可选模型分析（材料/远程响应摘要、指纹文本、查询建议），仅作参考。 | 
| 入口 | `supported_extensions`（`src/probe/mod.rs:711`）、`classify_metadata`（`:765`）、`classify_file`（`:846`）、`probe_material`（`:1296`）、`probe_material_large`（`:1368`）；`parse_probe_analysis`（`src/probe/model.rs:192`）、`analyze_material`（`:456`）、`analyze_remote`（`:468`）。 |
| 初始化 | 确定性：仅输入 `ProbeInput`/字节；模型分析：`ProbeConfig` + `&ModelRouter` + `SharePolicy`。【源码】`src/probe/mod.rs:29-60`、`src/probe/model.rs:102-130`。 |
| AppState | 否。 |
| Database | 否。 |
| Coordinator | 否。 |
| Workflow | 否。 |
| Config | 确定性无配置；模型分析使用 `ProbeConfig`（enabled/max_input_chars/timeout）与 `Role::Exploration` 路由（`src/probe/model.rs:311-316`）。 |
| 生命周期 | 无后台；纯计算/一次 async 模型请求。 |
| 副作用 | 确定性 probe：无网络、无子进程、无文件读取（`src/probe/mod.rs:1-8`）；模型分析：外发脱敏片段到模型（`src/probe/model.rs:397-477`）；远程探测网络请求**不在 probe 模块**，而在 `executor/tasks.rs:2755+`。 |
| 独立性 | 确定性 probe 完全离线只读可测（纯字节输入）；`parse_probe_analysis` 纯字符串；模型分析用本地 mock。 |
| 复用成本 | **低**（确定性部分最易复用；模型分析可选择保留，无 Store 依赖）。 |

### 3.7 `src/fingerprint/`（`mod.rs`、`local.rs`、`embedding.rs`、`local_model.rs`、`fusion.rs`、`release.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 指纹匹配服务与 KB 来源解析：`local` 关键词匹配；`embedding` 远程嵌入（KB 外发受许可门控）；`local_model` 本地模型索引匹配；RRF 融合；KB V2 发布包（`CURRENT`/manifest/APPROVED/哈希/policy/撤回）加载、校验、状态；`resolve_reference` 固定版本历史引用解析。 | 
| 入口 | `FingerprintService`（`src/fingerprint/mod.rs:160`）、`new/with_router/reconfigure`（`:205,212,219`）、`kb_load_status`（`:190`）、`test_connection`（`:275`）、`match_material`（`:384`）、`match_text`（`:498`）；`resolve_reference`（`src/fingerprint/release.rs:663`）；KB 状态常量与 `KbLoadStatus`（`release.rs:19-52`）。 |
| 初始化 | 仅 `FingerprintConfig`（及可选 `Arc<ModelRouter>`）；构造不读文件/不联网/不启子进程（`src/fingerprint/mod.rs:49-66,205-216`）；KB 在首次 `match_*`/`test_connection` 懒加载（`:174-185,282-371`）。 |
| AppState | 否（`FingerprintService`、`release`、`local` 均不依赖）。 |
| Database | 否（匹配/KB 加载/引用解析不访问 Store；历史引用内容由调用方从 Store 读出后传入）。 |
| Coordinator | 否。 |
| Workflow | 否。 |
| Config | `FingerprintConfig`（mode/base_url/api_key/api_key_env/model/timeout/kb_path/index_path/min_score/max_candidates/fusion/kb_share_allowed；`src/config.rs:137-195`）；`embedding` 模式可由 router 的 `Role::Embedding` 补齐端点字段（`src/fingerprint/mod.rs:70-105`）。 |
| 生命周期 | 无后台线程；`embedding_service` 自动启动 Python 子进程由 `AppState::ensure_embedding_service` 触发，不属于 `FingerprintService::new`（`src/embedding_service.rs:30-40,228-250`、`src/engine/mod.rs:481-518`）。 |
| 副作用 | `local`：只读 KB 文件、无网络；`embedding`：读取 API key/环境变量，发送 query + 全部 KB 条目（KB 外发要求 `config.kb_share_allowed && manifest.external_share_allowed && policy.external_share_allowed`，默认 config 为 false；`release.rs:383-385`、`mod.rs:421-442`、`embedding.rs:489-520`）；`local_model`：读 KB/index/meta 并向配置端点发送 query（**不检查 `kb_share_allowed`，不强制 loopback**；`local_model.rs:209-216,411-424`）；`resolve_reference`：只读 policy 与归档发布包，无网络（`release.rs:663-805`）。不写文件/SQLite，不自动记录 KB 引用。【源码】 |
| 独立性 | `local` 与 `resolve_reference` 可独立离线只读测试（`tests/kb_v2_acceptance.rs:455-500`、`src/fingerprint/tests.rs:3266-3417`）；`embedding/local_model` 需要 mock HTTP 或本地服务。 |
| 复用成本 | KB 加载/校验/引用解析 **低-中**（但 `release` 模块私有，需新增公开 API）；`embedding/local_model` 需明确外发边界；整体**中**。 |

### 3.8 `src/dialogue/`（`mod.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 两阶段模型咨询：小模型 organizer 整理可分享背景 → 推理模型返回结构化建议与依据；保留每步失败环节；纯服务，不读写 Store、不创建任务、不改事实。【源码】`src/dialogue/mod.rs:1-33,209-213,286-427`。 |
| 入口 | `DialogueService`（`src/dialogue/mod.rs:209`）、`new`（`:226`）、`with_router`（`:236`）、`reconfigure`（`:250`）、`is_configured`（`:272`）、`consult(&DialogueRequest) -> DialogueOutcome`（`:286`）。 |
| 初始化 | `DialogueConfig`（legacy）或显式 `Arc<ModelRouter>`；无 Store/AppState 参数。 |
| AppState | 否。 |
| Database | 否。 |
| Coordinator | 否。 |
| Workflow | 否。 |
| Config | `DialogueConfig`（base_url/api_key/small_model/reasoning_model/timeout；`src/config.rs:339-377`）或 router 的 `DialogueOrganizer`/`DialogueReasoning` 角色。 |
| 生命周期 | 无后台线程；`tokio::time::timeout` 包住每次模型调用（`src/dialogue/mod.rs:590-603`）；`Arc<RwLock<DialogueRuntime>>` 支持热更新。 |
| 副作用 | 外发 HTTP 模型请求（可计费）；输入/摘要/输出均经 `privacy::sanitize_text` 与长度裁剪（`:56-68,320-328,441-455,510-525`）；不写文件/DB。`DialogueRequest.problem_id` 字段存在但模块未使用（`src/types.rs:530-538`；`rg problem_id src/dialogue/mod.rs` 无结果）。 |
| 独立性 | 可独立调用与本地 mock 离线测试（`src/dialogue/tests.rs` 25 个单测）；不依赖 DB；需网络或 mock 才能真实调用模型。 |
| 复用成本 | **低**（接口干净；若作为 MCP/插件工具，只需对齐请求/响应 JSON 与 SharePolicy）。 |

### 3.9 `src/search/`（`mod.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 公开搜索：SearXNG/Tavily/Brave/DuckDuckGo/DeepSeek 五类 provider，返回结果与原始来源、按 canonical URL 合并重复来源；区分未配置/超时/错误/无结果。 |
| 入口 | `SearchService`（`src/search/mod.rs:128`）、`new`（`:142`）、`reconfigure`（`:149`）、`provider_name`（`:164`）、`is_configured`（`:173`）、`search(&SearchRequest) -> SearchOutcome`（`:186`）。 |
| 初始化 | 仅 `SearchConfig`；构造 reqwest client（禁重定向/超时，`src/search/mod.rs:106-120`）。 |
| AppState | 否。 |
| Database | 否。 |
| Coordinator | 否。 |
| Workflow | 否。 |
| Config | `SearchConfig`（provider/base_url/api_key/api_key_env/timeout_secs/max_results/count/need_content/ori_question/localization；`src/config.rs:253-336`）。 |
| 生命周期 | 无后台；每次 `search` 有外层 timeout（`:235-257`）。 |
| 副作用 | 外发 HTTP 搜索请求；查询先经 `privacy::sanitize_query`（`:218-233,702-743`）；API key 通过 provider 要求的 header/body 发送（`:403-513`）；不写文件/DB；错误不泄露 key/正文。 |
| 独立性 | 可独立调用，本地 mock 测试（`src/search/tests.rs` 34 个测试）；真实调用需网络。 |
| 复用成本 | **低**（与对话模块同样干净、无状态）。 |

### 3.10 `src/store.rs`

| 项目 | 描述 |
|---|---|
| 功能 | SQLite 持久化与单连接事务：题目/材料/指纹/任务/attempt/report/digest/messages/conclusions/knowledge/evidence/revisions/project_revisions/state_changes/kb_references/decision_runs/candidates/events/idempotency 等 24 张表；事件广播；所有状态查询；启动恢复写入；KB 引用与知识审计查询。 |
| 入口 | `Store::open(data_dir, event_retention)`（`src/store.rs:3793`）、`is_read_only`（`:3866`）、`with_tx`（`:3887`）、`read`（私有，`:3917`）；读方法如 `get_problem_record`（`:4022`）、`list_problem_records`（`:4055`）、`list_problem_summaries`（`:5419`）、`load_state`（`:4625`）、`load_state_with_record`（`:5342`）、`list_state_changes`（`:4701`）、`problem_overview`（`:4785`）、`list_kb_references`（`:4824`）、`kb_reference_audit`（`:4992`）、`list_knowledge_revisions`（`:5086`）、`get_report`（`:5175`）、`get_report_digest`（`:5227`）、`list_task_ledger`（`:5302`）；写方法如 `create_problem`（`:4104`）、`add_materials`（`:4286`）、`add_fingerprint`（`:4443`）、`record_kb_reference`（`:4794`）、`ingest_candidates`（`:5536`）、`claim_next_attempt_excluding`（`:6042`）、`finalize_attempt`（`:6435`）、`boot_recover_attempts`（`:5840`）。 |
| 初始化 | 仅 `data_dir` + `event_retention`；无 AppState 参数。`open` 会建目录/chmod/打开 SQLite/WAL/按需迁移（§3.10 副作用行）。 |
| AppState | 否（被 AppState 持有，自身不依赖）。 |
| Database | 自身即数据库层；几乎所有方法强依赖 SQLite 表结构。 |
| Coordinator | 否（不引用 Coordinator；部分方法供其调用）。 |
| Workflow | 否。 |
| Config | 仅构造参数 `event_retention`（默认 None，来自 `AppConfig.event_retention`，`src/config.rs:565`）；`ProblemRecord::policy` 接受全局 private markers（`src/store.rs:472-480`）。 |
| 生命周期 | 无后台线程；单个 `tokio::sync::Mutex<Connection>` 串行化进程内读写（`:500-507,3899,3921`）；`broadcast::channel(1024)` 通知 SSE/loop（`:3855,3878-3885`）。 |
| 副作用 | `open`：`create_dir_all`、chmod 0700、创建/打开 `baton.db`、`busy_timeout=5s`、WAL/NORMAL/foreign_keys、`version < 3` 时事务执行 `migrate_to_v1/v2/v3` 并写 `user_version=3`、chmod DB/WAL/SHM 0600；版本高于当前才以 `SQLITE_OPEN_READ_ONLY` 打开（但仍 chmod DB 文件）（`src/store.rs:3793-3864`）。写事务提交后再次 chmod（`:3906-3908`）；`append_event_tx` 在 `event_retention=Some(limit)` 时删除旧 `events`（`:3930-3978`，尤其 `:3954-3966`），`state_changes` 不裁剪。KB 引用写入只在显式 `record_kb_reference`/`import_legacy_kb_excerpts`（`:4794,4878`）；匹配本身不写引用。 |
| 独立性 | `Store::open` 需可写数据目录且可能迁移；**无普通只读构造**（`read_only` 只在 schema 版本更高时自动置真，`:3805-3822,3862`）。读方法本身是 SELECT，但不启动后台。新建独立只读连接需新增代码。 |
| 复用成本 | 读方法复用 **中**（需新只读 open + 只暴露白名单查询）；整体状态机 **高**。 |

### 3.11 `src/config.rs`、`src/config_api.rs`、`src/config_profiles.rs`

| 项目 | 描述 |
|---|---|
| 功能 | `config.rs` 定义 `AppConfig` 及全部模块配置结构，加载 TOML + `BATON_*` 环境变量、合并 legacy 配置为统一 provider/model/pool/role router；`config_api.rs` 提供脱敏配置视图、配置热更新/校验/连接测试/provider 模型探测；`config_profiles.rs` 管理 `model_profiles.toml` 中的模型方案 CRUD 与 apply。 |
| 入口 | `AppConfig::try_load`（`src/config.rs:2051`）、`from_env`（`:1916`）、`effective_router`（`:2313`）、`enable_mock`（`:2295`）、`for_tests`（`:2300`）；`ConfigRuntime`（`src/config_api.rs:33`）、`build_view`（`:188`）、`get_config/put_config`（`:1550,1555`）、`apply_config_change`（`:1527`）、`test_config`（`:1590`）、`provider_models`（`:1761`）；`model_profiles_path`（`src/config_profiles.rs:59`）、`list/create/update/delete/apply_profile`（`:822,842,927,985,1010`）。 |
| 初始化 | `config.rs` 无运行时依赖；`config_api`/`config_profiles` 强依赖 `Arc<AppState>` 与 `ConfigRuntime`。 |
| AppState | `config.rs` 否；`config_api`/`config_profiles` **强依赖**。 |
| Database | 否（不直接访问 Store；通过 AppState 热更新服务）。 |
| Coordinator | 否。 |
| Workflow | `config_api` 热更新时重建 `planner_from_app_config_with_tools`（`src/config_api.rs:1491-1499`）。 |
| Config | 自身定义/消费全部配置对象：`WorkflowConfig`（`src/config.rs:48`）、`FingerprintConfig`（`:137`）、`SearchConfig`（`:253`）、`DialogueConfig`（`:339`）、`ProbeConfig`（`:379`）、`EmbeddingServiceConfig`（`:419`）、`LimitsConfig`（`:458`）、`AppConfig`（`:499-560`）。 |
| 生命周期 | 无后台常驻线程；`apply_hot_reload` 会 `tokio::spawn(ensure_embedding_service)`（`src/config_api.rs:1501-1504`），可能启动/停止 Python 嵌入服务；配置文件读写为同步文件操作。 |
| 副作用 | `try_load` 只读文件与环境变量（不写配置）；`config_api` PUT/`config_profiles` CRUD/apply **写 `config.toml`/`model_profiles.toml`（0600 原子写）**，且将明文 `api_key` 序列化到文件（`src/config_api.rs:1439-1485,1170+`、`src/config_profiles.rs:579-591,666-711`）；`config_api`/`provider_models` 做真实网络请求（`:1761-1797,1881-2038`）；`GET /api/config` 会调用 `resolved_api_key()` 读取环境变量判断是否已配置（`:201,241,299` → `src/llm/mod.rs:73-84`）；Debug 对 api_key 脱敏（`src/config.rs:63-66,159-166,268-282,347-356`）。 |
| 独立性 | `config.rs` 可无 AppState 独立加载/测试；`config_api`/`config_profiles` 不能离开 `AppState` 直接运行。 |
| 复用成本 | 配置结构加载 **低**；配置 HTTP/热更新/方案持久化 **高**（与 AppState/Services 热重配强耦合；与 DSH profile/credentials 功能重叠）。 |

### 3.12 `src/types.rs`

| 项目 | 描述 |
|---|---|
| 功能 | 共享协议/视图/持久化投影类型：`ProblemStatus`、`ModuleStatus`、`TaskKind`、`DecisionContext`、`PlanOutput`/`PlanResult`、`SharePolicy`、`FingerprintInput/Result/Candidate`、`DialogueRequest/Outcome`、`SearchRequest/Outcome`、`KnowledgeItem/Revision/Evidence`、`StateChangesResponse`、`ProblemOverview`、`ProblemSummaryView`、`KbReferenceInput/View/Resolution`、`CapabilitiesView`、`API_VERSION="v1"` 等。 |
| 入口 | 全部 `pub` 类型；关键行：`API_VERSION` `:9`、`ModuleStatus` `:312-333`、`KbReferenceIdentity` `:339`、`FingerprintInput` `:405`、`TaskKind` `:578-601`、`SharePolicy` `:549-570`、`DecisionContext` `:1505-1536`、`StateChangesResponse` `:1251-1260`、`ProblemOverview` `:1276-1285`、`KbReferenceInput/View/Resolution` `:1094-1189`、`ProblemSummaryView` `:1893-1910`。 |
| 初始化 | 无（纯数据/序列化）。 |
| AppState / Database / Coordinator / Workflow | 全部**否**。 |
| Config | 类型本身不读配置；部分类型承载配置/策略（`SharePolicy`、`BudgetView`、`CapabilitiesView`）。 |
| 生命周期 | 无。 |
| 副作用 | 无（`serde` 序列化/反序列化、纯函数）。 |
| 独立性 | 完全离线只读、可独立复用；是接口对齐的首选共享契约。 |
| 复用成本 | **低**（但若改变已有字段/序列化会同时影响 Engine、HTTP/WebUI 与测试，应只做增量导出/新增 DTO）。 |

### 3.13 模型调用与模型路由：`src/llm/`（`mod.rs`、`openai.rs`）

| 项目 | 描述 |
|---|---|
| 功能 | 统一模型层：Provider/Model/Pool/Role 配置解析；`ModelRouter` 按角色解析目标、顺序 failover、超时/截断自动升级、provider 冷却、并发 hedge；`openai.rs` 实现 OpenAI 兼容 Chat Completions/Embeddings/Models HTTP 客户端。 |
| 入口 | `resolve_api_key`（`src/llm/mod.rs:73-84`）、`ProviderConfig`（`:106-151`，Debug 脱敏 `:128-137`）、`ModelConfig`/`PoolConfig`/`Role`/`RoleConfig`（`:155-285`）、`ModelRouter::new/resolve_role/chat/chat_target/embeddings/probe_provider`（`:836,993,1115,1126,1538,1077`）、`router_from_workflow_config/router_from_dialogue_config/router_from_fingerprint_config`（`:1787,1832,1888`）；`openai` 请求函数（`src/llm/openai.rs:377,604,671`）。 |
| 初始化 | 仅配置数据；`ModelRouter::new` 构造禁重定向 reqwest client（`src/llm/mod.rs:842-847`）；不读文件/DB/不启动进程。 |
| AppState | 否。 |
| Database | 否。 |
| Coordinator | 否。 |
| Workflow | 否（Workflow、Dialogue、Probe、Fingerprint 反过来使用它）。 |
| Config | `ProviderConfig{kind,base_url,api_key,api_key_env,timeout_secs}`、`ModelConfig{temperature,max_tokens,context_length,reasoning_effort,cost,...}`、`PoolConfig{members}`、`RoleConfig`；`AppConfig::effective_router` 把 legacy 字段物化为统一 router（`src/config.rs:2313-2450`）。API key 在每次请求时由 `resolve_api_key` 直读或从指定环境变量读取，仅在 `Authorization: Bearer` 头发送（`src/llm/openai.rs:413-414,621-622,684-685,780-781`）。 |
| 生命周期 | 无后台常驻；hedge 时用并发任务（`src/llm/mod.rs:1308-1525`），调用结束/失败时 abort 其余成员。 |
| 副作用 | 外发 HTTP 网络请求；无文件/DB 写入；响应体 4MiB 上限（`:24`）、错误不回显 body/key（`src/llm/openai.rs:5-7,240+`）；超时/截断升级与 pool failover（`:34-62,600-745,1148-1297`）。 |
| 独立性 | 纯路由解析/URL 归一化/脱敏可无网络测试；请求测试用本地 mock（`src/llm/tests.rs` 37 个）。 |
| 复用成本 | **低-中**；但 DSH 已原生提供 provider/模型/凭据/热更新，若 Baton 侧仅保留离线指纹/对话服务，可减少重复模型配置或明确由谁持有密钥。 |

### 3.14 Knowledge Base V2 相关模块

| 项目 | 描述 |
|---|---|
| 组成 | 运行时：`src/fingerprint/release.rs`（发布包/来源/状态/引用解析）、`src/fingerprint/local.rs`（JSONL 解析/校验/撤回过滤/缓存/内嵌回退）、`src/fingerprint/local_model.rs` 与 `embedding.rs`（会调用嵌入端点）、`src/fingerprint/fusion.rs`；工程侧：`src/store.rs` 的 `kb_references`/`knowledge_*` 表与查询；离线治理：`scripts/knowledge/build_release.py`、`release_tool.py`（发布/审批/激活/回滚/状态，使用独立 `kb_catalog.sqlite`）。 |
| 入口 | `resolve_source`（`release.rs:325`，模块私有）、`metadata` 解析（`release_manifest_path:183`、`read_manifest:235`、`validate_approval:260`、`find_policy:292`）、`outbound_allowed`（`:558`，私有）、`resolve_reference`（`:663`，公开）；`local::load_kb`（`local.rs:87`，`pub(super)`）；`FingerprintService::kb_load_status`/`test_connection`/`match_*`；`Store::{record_kb_reference,list_kb_references,kb_reference_audit,import_legacy_kb_excerpts}`；`release_tool.py` 的 `validate_release_dir:54`、`activate_impl:147`、`cmd_build:192`、`cmd_activate:364`、`cmd_recover:371`、`cmd_status:443`。 |
| 初始化 | 运行时加载只需 `FingerprintConfig` + 文件系统；发布/激活/恢复 Python 工具需要 `kb_catalog.sqlite`（`status` 不需要；文件头 `release_tool.py:10-11` 说明 activate 不重写 policy）；不依赖 `AppState`/`problem_id`/SQLite（工程侧历史引用读取除外）。 |
| AppState | 运行时 KB 模块 **否**；`http` KB 端点需要 AppState（间接依赖 Store/ConfigRuntime）。 |
| Database | 运行时 KB 加载/校验/状态/`resolve_reference` **否**；历史引用列表/审计来自 SQLite `kb_references`、`fingerprints`、`knowledge_evidence`、`conclusions`（需 `problem_id`）；治理 Python 工具依赖 `kb_catalog.sqlite`。 |
| Coordinator | 否。 |
| Workflow | 否。 |
| Config | `FingerprintConfig`：`kb_path`（文件/目录/`manifest.json`）、`kb_share_allowed`、mode/threshold/index/fusion；`external_share_allowed` = config `kb_share_allowed` && manifest `external_share_allowed` && policy `external_share_allowed.unwrap_or(true)`（`release.rs:383-385`；legacy 仅 config，`:439,464`）。 |
| 生命周期 | 无后台；KB 解析结果按 `kb_path` 缓存在 `FingerprintService` 内（`local.rs:142-158`）；`policy.json` 每次 `resolve_reference` 重新读取（`release.rs:599-619,703`）；发布包切换需 `reconfigure` 或新服务清缓存。 |
| 副作用 | 运行时只读文件、不写文件/SQLite/不联网（`local` 匹配）；`embedding` 仅在 `outbound_allowed` 为真时外发 query + KB 条目；`local_model` 发送 query（含脱敏 `local_text`，不检查 `kb_share_allowed`，见 §9）；不自动记录 `kb_references`；`record_kb_reference`/`import_legacy_kb_excerpts` 是显式写路径。 |
| 独立性 | 发布包校验/状态/引用解析可完全离线独立测试（`src/fingerprint/tests.rs:3266-3417`、`tests/kb_v2_acceptance.rs:455-500`）；公共类型/函数可见性不足（`release` 为私有 `mod`，仅重导出 `resolve_reference`、`KbLoadStatus`；`KbEntry`/`load_kb` 为 `pub(super)`，`src/fingerprint/mod.rs:25-27`、`local.rs:44-55`）。 |
| 复用成本 | **低-中**（核心逻辑已独立，低改动即可暴露只读快照/条目查询 API；需避免调用 `embedding`/`local_model` 网络匹配）。 |

### 3.15 支撑模块：`snapshots/`、`embedding_service.rs`、`privacy.rs`、`http.rs`/`web/`、`demo.rs`/`tests/`

| 模块 | 功能/依赖/副作用/独立性/复用成本摘要 |
|---|---|
| `src/snapshots/mod.rs` | 快照写入/校验/恢复/启动对账：`write_attempt_snapshot:330`（temp 目录 → 校验 → 原子发布）、`validate_snapshot:765`、`restore_into_workspace:989`、`reconcile_startup:1244`（删除 `.tmp*`/孤儿目录，`src/snapshots/mod.rs:1343-1352`）。依赖 `data_dir`、problem/task/attempt ID、filesystem；AppState/DB/Coordinator/Workflow 否；副作用为文件写入/删除；可在 tempdir 独立测试（16 个单测）；复用成本**中**（路径校验与原子发布可单独复用）。 |
| `src/embedding_service.rs` | `should_auto_start:30`（仅 `local_model` + auto_start + loopback base_url）、`start_if_needed:228`、`stop_child:246`；创建日志目录/文件、探测 `/health`、探测 Python 依赖、spawn `serve_embeddings.py` 子进程，超时/停止清理。依赖 `AppConfig`/`data_dir`；AppState/DB/Coordinator/Workflow 否；副作用明显；仅由 `main`/`AppState`/配置热更新调用；复用成本**中**（只读服务不应触发）。 |
| `src/privacy.rs` | `sanitize_text:46-83`、`sanitize_query:86-107`、`sanitize_for_log:110`；纯函数，依赖 `SharePolicy`；无 DB/AppState/网络；完全离线；复用成本**低**（Baton 独有能力，DSH 凭据脱敏不能替代 private markers/candidate 脱敏）。 |
| `src/http.rs` + `web/` | `router:61-208` 全部路由；`local_request_guard:273-322`（仅回环 Host/Origin 写保护、非浏览器本地请求允许）；`security_headers:325`；静态资源 `include_str!:33-36`；SSE `stream_events:943-1016` 每连接 spawn 任务、500ms 轮询/订阅广播、历史过期发 `reset`；所有业务 handler 绑定 `Arc<AppState>`。`web/app.js` 通过 `/api` 与 SSE 使用全部既有接口（`web/app.js:27,200-201,855-898`）。复用成本**高**（只读服务不应依赖 HTTP/WebUI，但保持 API 不变可零风险保留）。 |
| `src/demo.rs`、`tests/`、`examples/` | `run_m1_demo:138` 启动真实 in-process Axum + `AppState::start` + Mock，验证 M1；`run_acceptance:477` 当前主要跑 M1 并提示 `cargo test`；`tests/common/mod.rs:1038-1143` 的 `TestApp` 使用 tempdir + `AppState::start` + ephemeral loopback；集成测试覆盖 M1/M2/EC/工具/模型/KB（列表见 §11）。全部对 `AppState`、公开模块路径、HTTP JSON 形状、DB schema 有回归约束。复用成本体现为**回归约束**而非代码复用。 |

### 3.16 模块依赖 Mermaid 图

```mermaid
flowchart TD
  subgraph Entry["入口与传输层"]
    Main["src/main.rs"]
    Demo["src/demo.rs"]
    Http["src/http.rs + web/"]
    ToolsApi["src/tools_api.rs"]
    ConfigApi["src/config_api.rs / config_profiles.rs"]
  end

  subgraph Core["有状态运行时（强依赖 AppState/Store）"]
    Engine["src/engine/ (AppState, Coordinator, actions, rounds)"]
    Store["src/store.rs (SQLite)"]
    Executor["src/executor/"]
    Observer["src/observer/"]
    Snapshots["src/snapshots/"]
  end

  subgraph Services["可独立服务（无 AppState/Store）"]
    Workflow["src/workflow/ (Planner + LlmPlanner)"]
    Tools["src/tools/ (ToolManager/配置)"]
    Probe["src/probe/"]
    Fingerprint["src/fingerprint/ (KB V2 + match)"]
    Dialogue["src/dialogue/"]
    Search["src/search/"]
    Llm["src/llm/ (ModelRouter/openai)"]
    Config["src/config.rs"]
    Types["src/types.rs"]
    Privacy["src/privacy.rs"]
    EmbedSvc["src/embedding_service.rs"]
  end

  subgraph Offline["离线治理工具"]
    KBRelease["scripts/knowledge/*.py (kb_catalog.sqlite)"]
  end

  Main --> Engine
  Main --> Http
  Demo --> Engine
  Demo --> Http
  Http --> Engine
  ToolsApi --> Engine
  ConfigApi --> Engine
  Engine --> Store
  Engine --> Workflow
  Engine --> Executor
  Engine --> Observer
  Engine --> Fingerprint
  Engine --> Tools
  Engine --> Config
  Engine --> EmbedSvc
  Executor --> Store
  Executor --> Snapshots
  Executor --> Search
  Executor --> Dialogue
  Executor --> Fingerprint
  Executor --> Tools
  Executor --> Llm
  Executor --> Probe
  Observer --> Store
  Workflow --> Tools
  Workflow --> Llm
  Workflow --> Privacy
  Fingerprint --> Llm
  Fingerprint --> Privacy
  Dialogue --> Llm
  Dialogue --> Privacy
  Search --> Privacy
  Probe --> Llm
  Probe --> Privacy
  Tools --> Config
  Workflow --> Config
  Fingerprint --> Config
  Dialogue --> Config
  Search --> Config
  Llm --> Config
  Engine --> Types
  Store --> Types
  Executor --> Types
  Workflow --> Types
  Tools --> Types
  Fingerprint --> Types
  Dialogue --> Types
  Search --> Types
  Probe --> Types
  KBRelease -. "读写发布包文件" .-> Fingerprint
```

### 3.17 独立性/复用成本总表

| 模块 | 依赖 AppState | 依赖 Store/SQLite | 依赖 Coordinator | 依赖 Workflow | 可独立只读测试 | 复用成本 |
|---|---|---|---|---|---|---|
| `workflow` | 否 | 否 | 否 | 自身 | 是（Mock/validate 纯函数） | 中 |
| `engine` | 是 | 是 | 是 | 是 | 仅少量 helper | 高 |
| `executor` | 否 | 是 | 否 | 否 | 部分子函数（多数 `pub(crate)`） | 中高 |
| `observer` | 否 | 是（读写） | 否 | 否 | `detect.rs` 是；服务需临时 DB | 中 |
| `tools`（不含 `tools_api`） | 否 | 否 | 否 | 否 | 是（纯内存/只读文件） | 低-中 |
| `tools_api` | 是 | 间接 | 否 | 否 | 否 | 高 |
| `probe`（确定性） | 否 | 否 | 否 | 否 | 是、完全离线 | 低 |
| `probe::model` | 否 | 否 | 否 | 否 | 解析纯函数；调用需 mock | 低 |
| `fingerprint`（local/KB） | 否 | 否 | 否 | 否 | 是（文件只读） | 低-中 |
| `fingerprint`（embedding/local_model） | 否 | 否 | 否 | 否 | 解析可测；匹配需 mock/服务 | 中 |
| `dialogue` | 否 | 否 | 否 | 否 | 是（mock 模型） | 低 |
| `search` | 否 | 否 | 否 | 否 | 是（mock 搜索） | 低 |
| `llm` | 否 | 否 | 否 | 否 | 路由纯函数可测；HTTP 用 mock | 低-中 |
| `privacy` | 否 | 否 | 否 | 否 | 是、完全离线 | 低 |
| `types` | 否 | 否 | 否 | 否 | 是 | 低 |
| `config`（加载） | 否 | 否 | 否 | 否 | 是 | 低 |
| `config_api`/`config_profiles` | 是 | 否 | 否 | 热重配 planner | 否 | 高 |
| `store`（读方法） | 否（构造需开放只读入口） | 是 | 否 | 否 | SELECT 逻辑只读，但 `Store::open` 有写副作用 | 中 |
| `http` / `web` | 是 | 间接 | 间接 | 间接 | 否 | 高 |
| `snapshots` | 否 | 仅输入/输出结构；文件操作 | 否 | 否 | tempdir 独立测试 | 中 |

---

## 4. 可直接复用的模块

按“可直接保留/仅需薄适配”排序：

1. **`src/types.rs` 共享协议类型**：无需运行时依赖，已序列化；适合作为 MCP JSON 视图与 DSH skill 契约的基础。注意 DTO 输出应白名单序列化，避免把 `PrivateMarkers` 内部字段直接透传。
2. **`src/privacy.rs`**：Baton 独有的 SharePolicy/candidate 脱敏，DSH 的凭据脱敏不覆盖私有标记和 flag 形态，应保留并在只读服务中复用。
3. **`src/probe/` 确定性解析**：`probe_material`/`probe_material_large` 为纯函数，可独立用于只读元数据/材料分析；注意它接受字节输入，不读路径，适合放在内存/上传管线上。
4. **`src/fingerprint/release.rs` + `local.rs` 的 KB V2 加载/校验/状态/历史引用逻辑**：只依赖 `FingerprintConfig` 与文件系统；`local` 匹配无网络。当前实现已通过单测与 `tests/kb_v2_acceptance.rs`（源码审计，未运行）。需要新增少量 `pub` 包装函数（见 §5、§9）。
5. **`src/fingerprint/release.rs::resolve_reference`（已公开）**：可直接复用，用于历史固定版本解析/撤回状态；调用方必须传入真实授权判定，不能照搬 HTTP 的 `true`。
6. **`src/dialogue/mod.rs` 与 `src/search/mod.rs`**：无状态纯服务、接口清晰；若 DSH 侧需要，可作为外部 MCP 工具/独立 HTTP 能力提供（含网络/计费副作用，需用户授权后调用）。若只做只读 KB 服务，本轮不暴露它们。
7. **`src/tools/mod.rs` 的 `ToolManager` 与 `src/tools/store.rs` 的配置校验/路径/原子写核心**：适合保留为配置/目录层；但其执行语义（shell/SSH/MCP）应继续由原 Executor 或 DSH 原生工具承担，不要在新只读 MCP 中暴露。
8. **`src/llm/` 统一 router（解析与脱敏部分）**：如果 Baton 侧仍需模型调用（例如未来对话/模型 Probe），可继续用；只读 KB MCP 不需要初始化 router，也**不应**读取或转发任何 API key。
9. **`src/store.rs` 的只读查询 SQL 与类型**：`list_state_changes`、`list_kb_references`、`kb_reference_audit`、`list_knowledge_revisions`、`list_knowledge_evidence_revision`、`list_task_ledger`、`get_report_digest`、`list_problem_summaries`、`problem_overview` 等已返回带 `truncated`/`total` 或边界限制的视图（如 `StateChangesResponse` 带 `total/returned/truncated`，`src/types.rs:1251-1260`；`list_state_changes` limit clamp 1..200，`src/store.rs:4708-4712`）。需要新增**只读连接构造**与白名单包装。
10. **`src/snapshots/mod.rs` 的路径校验与原子快照逻辑**：若后续保留 Baton 执行层可复用；本轮只读 MCP 不应触发快照读写。
11. **离线 Python 治理工具 `scripts/knowledge/release_tool.py`**：`validate_release_dir`/`cmd_status` 可离线校验发布包与当前状态；它不是只读 MCP 的运行时必需依赖，可作为独立校验工具保留。【源码】`scripts/knowledge/release_tool.py:54,443-474`。

---

## 5. 必须解耦的模块及原因

| 模块/入口 | 为什么不能直接被外部宿主/ MCP 复用 | 建议解耦方式 |
|---|---|---|
| `AppState::start`（`src/engine/mod.rs:281-357`） | 建目录、抢 `.baton.lock`、打开/迁移 SQLite、启动 Observer/Coordinator/backfill 后台、刷新 MCP（子进程/网络）、恢复写入 interrupted report/状态；外部只读调用会改状态并有并发冲突。 | 只读服务完全不调用；启动 Baton 主服务与只读 MCP 作为两条独立入口。 |
| `Store::open`（`src/store.rs:3793-3864`） | 即使“只读查询”也会 `create_dir_all`、chmod 0700/0600、设置 WAL、必要时执行 schema v1→v3 迁移与回填；schema 高于当前时的只读分支仍 chmod DB 文件（`:3813`）。 | 新增 `Store::open_read_only`（或独立只读 SQLite helper）：`OpenFlags::SQLITE_OPEN_READ_ONLY`、`busy_timeout`、不建目录/不 chmod/不迁移/不设 WAL；数据库中不存在时返回明确错误；写方法一律拒绝。 |
| `http::router` / `http.rs` handlers（`src/http.rs:61-208`） | 全部业务 handler 需要 `Arc<AppState>`；即使 `GET` 只读接口也依赖完整启动与 DB/COnfigRuntime；且有 `local_request_guard`、SSE 连接 spawn 任务等。 | 不把 HTTP 作为唯一只读入口；若复用逻辑，应下沉为无 AppState 的只读函数（或在只读服务内调用 Store 只读连接）。 |
| `tools_api.rs`（`src/tools_api.rs`） | 所有 handler 绑定 AppState；直接写 `tools.toml`/`ssh_hosts.toml`，执行 SSH 测试/刷新 MCP（网络/子进程），且混合业务逻辑。 | 只读 MCP 不暴露 tools/ssh/mcp 配置写操作；只保留 `ToolManager` 的只读目录/可用性查询（如需）并由独立配置快照提供。 |
| `config_api.rs` / `config_profiles.rs` | 需要 AppState；PUT/CRUD/apply 会写 `config.toml`/`model_profiles.toml`（含明文 api_key）并热更新服务、可能启停 embedding 子进程；`config/test` 发网络请求。 | 只读 MCP 只读取 `AppConfig`（或直接读 KB 配置字段），绝不写配置、不调用 test/apply、不输出 api_key；凭据留在 Baton 进程内。 |
| `engine/rounds.rs`（`src/engine/rounds.rs:439-732`） | 一轮决策涉 DecisionContext（DB/blob）、事务插入 `decision_runs`、调用 planner、commit 状态机、证据校验；与 `problem_id`、`target_revision`、`control_epoch`、reports/messages processed 强耦合。 | 本轮不迁；若未来 DSH 接管决策，只能把 `DecisionContext`/`PlanOutput` 作为协议并保留 Baton 侧校验/提交（或明确放弃这些不变量）。 |
| `engine/actions.rs` | 写操作状态机（创建题目/上传/控制/候选裁定/快照恢复），每个都改 DB/文件并触发后续 round。 | 只读 MCP 不调用；分别暴露只读查询 DTO。 |
| `executor::Executor::run_attempt`（`src/executor/mod.rs:191`） | 以 `problem_id/task_id/attempt_id` 加载上下文、写工作区/快照/log、调用 Store finalize；执行 shell/SSH/MCP 有外部副作用。 | 不把执行能力放进只读 MCP；若 DSH 接管执行，需另行设计沙箱与状态回写（不在本轮范围）。 |
| `ObserverService::process_pending`（`src/observer/mod.rs:95-224`） | 写 `candidates`/`candidate_events`/`report.observer_processed`；依赖 Store 写连接。 | 只读服务只读取已存在的 `candidates`/事件/摘要（通过只读 SQLite）；不触发扫描/标记。 |
| `fingerprint::FingerprintService::test_connection` 的 embedding/local_model 分支（`src/fingerprint/mod.rs:275-372`） | Local 分支仅读 KB；但 Embedding/LocalModel 分支会向 embedding 端点发送固定测试文本（网络请求/读取 api key），且 Embedding 分支不校验 KB 哈希。 | 只读 KB 状态/校验不走 `test_connection`；新增纯本地 `release` 快照 API 或只允许 `mode=Local` 的本地加载函数；绝不触发网络。 |
| `fingerprint::local_model::match_*`（`local_model.rs:411-424`） | 会向配置的 `base_url` 发送 query；源码未检查 `kb_share_allowed`、未强制 loopback（见 §9），若被只读服务误调用可能外发脱敏文本。 | 只读服务不调用任何 `match_*`；只暴露加载/元数据/引用解析；若未来要暴露匹配，须在配置层强制 loopback 或显式授权并增加外发审计。 |
| `release.rs`/`local.rs` 的私有类型与函数（`src/fingerprint/mod.rs:25-27`、`local.rs:44-55`） | `release` 为私有模块，只重导出 `resolve_reference` 与 `KbLoadStatus`；`KbReleaseManifest`、`KbEntry`、`resolve_source`、`load_kb*` 外部不可直接调用。 | 在 `fingerprint` 根新增只读公开函数/结构（如 `load_kb_snapshot(config) -> KbSnapshot`、`parse_release_status(config)`），不改变现有私有结构/行为；或在同 crate 新模块中调用私有实现。 |
| `embedding_service.rs` | 可启动 Python 子进程并写日志（`src/embedding_service.rs:129-185`）。 | 只读 MCP 不调用 `ensure_embedding_service`/`start_if_needed`；不读取模型路径/不启子进程。 |

## 6. 状态归属与数据边界

### 6.1 状态归属十问

1. **哪些模块调用时会隐式创建题目？**
   **没有隐式创建题目的路径**。创建题目唯一非测试调用链是 HTTP `POST /api/problems` → `AppState::create_problem`（`src/http.rs:141,627-662`；`src/engine/actions.rs:805-922`）→ `Store::create_problem`（`src/store.rs:4104-4284`）。`Store::record_kb_reference`/`ingest_candidates`/`finalize_attempt` 等都要求 `problem_id` 已存在（如 `record_kb_reference` 校验问题存在，`src/store.rs:3136-3147`；`ingest_candidates` 校验 problem，`:5545-5550`）。`Store::open`/`recover_startup` 不创建新 problem，只恢复/修改已有记录。【源码】

2. **哪些模块调用时会隐式创建任务、attempt、report 或状态变更？**
   - 任务/attempt：`rounds::commit_round_tx`（`src/engine/rounds.rs:1935-2064`）创建 `tasks` 与首个 `task_attempts`；`apply_material_effects` 为 waiting_material 任务补建 attempt（`src/engine/actions.rs:1122-1154`）；`retry_task`（`:2888-2900`）、`restore_snapshot`（`:3093-3106`）插入新 attempt；`cancel_queued_and_signal_tx`（`:1405-1489`）可能插入 cancelled report；`Store::claim_next_attempt_excluding` 把 queued attempt 改 running 并可能在取消时插 report（`src/store.rs:6117-6170`）。
   - report/状态变更：`Store::finalize_attempt` 写 `reports`、`report_digests`、usage、events、attempt/task/problem 状态（`src/store.rs:6435-6439,7553+`）；`Store::boot_recover_attempts` 写 interrupted report/decision_run 状态/events（`:5840-6014`）；`Store::revert_attempt_to_queued_for_restart` 写 cancelled report/events（`:6441-6489`）；`Store::ingest_candidates` 写 `candidates`/`candidate_events`/events（`:5536-5695`）；`Observer` 调 `mark_observer_processed`（`src/observer/mod.rs:214-224`）；`Store::record_kb_reference`/`import_legacy_kb_excerpts` 写 `kb_references`+`state_changes`（`:4794,4878`）。
   - 其他状态机写操作：`post_message`/`update_target`/`control`/`decide_candidate`/`verify_knowledge`（`src/engine/actions.rs:1561,1772,1965,2492,2615`）均在事务中写库/事件/idempotency。以上均为显式业务操作或后台调度触发，不是“读请求副作用”（`Store` 的 `read` 方法均为 SELECT；`src/store.rs:3917-3923`）。【源码】

3. **哪些构造函数会自动打开 SQLite？**
   只有 `Store::open` 自身（`src/store.rs:3793`）通过 `Connection::open` 打开 `baton.db`；它由 `AppState::start` 调用（`src/engine/mod.rs:289`）。`Executor::new`、`ObserverService::new`、`FingerprintService::new/with_router`、`DialogueService::new/with_router`、`SearchService::new`、`ToolManager::from_config` 都不打开 SQLite（`src/executor/mod.rs:142-167`、`src/observer/mod.rs:77-82`、`src/fingerprint/mod.rs:49-66,205-216`、`src/dialogue/mod.rs:226-247`、`src/search/mod.rs:142-146`、`src/tools/mod.rs:279-293`）。【源码】

4. **哪些初始化步骤会启动 Coordinator、Observer、HTTP Server 或模型子进程？**
   - `AppState::start` 在 `start_workers` 中 spawn Observer loop、Coordinator loop、历史指纹回填任务（`src/engine/mod.rs:356,360-396`）；`main.rs:117-143` 之后启动 `ensure_embedding_service`（可能 spawn Python，`src/main.rs:119`、`src/embedding_service.rs:137-195`）并 bind Axum HTTP（`src/main.rs:121`）；`http::router` 构造本身只建路由，SSE 连接时才 spawn 任务（`src/http.rs:943-961`）；`AppState::start` 还会 `refresh_all_mcp`（可能 spawn MCP stdio/SSH 子进程或发 HTTP，`src/engine/mod.rs:351-354`、`src/tools/mcp.rs:388-504`）。
   - `config_api::apply_hot_reload` 会 `tokio::spawn(ensure_embedding_service)`（`src/config_api.rs:1501-1504`）；`tools_api::test_ssh_host` 启动 ssh 进程，`refresh_tools`/`test_mcp_server` 触发 MCP discovery（`src/tools_api.rs:462,774,1190`）。【源码】

5. **哪些模块会尝试取得 `.baton.lock`？**
   只有 `engine::acquire_data_dir_lock`（`src/engine/mod.rs:42-77`），由 `AppState::start` 调用（`:286`）。Unix 下创建/打开 `data_dir/.baton.lock` 并 `flock(LOCK_EX|LOCK_NB)`，写 PID；shutdown/Drop 释放（`:457-462`）；非 Unix 为 `Noop`（`:72-76`）。`Store::open` 与所有其他模块都不检查该锁（`src/store.rs` 无锁代码），因此第二个进程直接使用 `Store::open`/SQLite 可绕过互斥。【源码】

6. **是否可以在完全只读的情况下读取已有 Baton State 的历史记录及知识引用？**
   **逻辑上可以，但现有公共入口不方便**：`list_state_changes`、`list_kb_references`、`kb_reference_audit`、`list_knowledge_revisions`、`list_knowledge_evidence_revision`、`problem_overview`、`list_problem_summaries`、`get_report_digest`、`list_task_ledger` 等方法都只执行 SELECT（`src/store.rs:4701-4784,4824-4873,4992-5083,5086-5174,5419-5473` 等），但获得 `Store` 的公共构造只有 `Store::open`，它会建目录/chmod/WAL/迁移（`src/store.rs:3793-3864`）。`AppState::start` 还有锁/后台/恢复写入。新增 `Store::open_read_only`（`SQLITE_OPEN_READ_ONLY` + `busy_timeout`，不迁移/不 chmod/不建目录）即可用同一批 SELECT 方法只读读取；`state_changes` 不随 `event_retention` 裁剪（`src/store.rs:4700` 注释），而 `events` 可能被裁剪（`:3954-3966`）。【源码+推断】

7. **在 Baton 独立进程已经运行时，另一个只读进程访问数据具有什么限制？**
   - `.baton.lock` 是 advisory，只阻止第二个 `AppState::start`（`src/engine/mod.rs:57-65`），不阻止 SQLite 读者；外部进程可绕过。
   - 权限：数据目录 0700、DB/WAL/SHM 0600，同 OS 用户可读，其他用户不可读（`src/store.rs:524-534,3906-3908`）。
   - WAL：主进程使用 WAL + `busy_timeout=5s`（`:3799,3824`），其他只读 SQLite 连接通常可与写者并发读取已提交状态；但若 `-wal/-shm` 权限/缺失、只读文件系统或写者 checkpoint 行为可能影响（【推断】，需实际验证；代码未配置 `wal_autocheckpoint`）。外部长读事务可能阻止 checkpoint/WAL 回收（【推断】）。
   - 迁移：若主进程尚未启动/旧库尚未迁移，只读连接不能触发迁移；主进程启动时才迁移。
   - 写入竞争：Baton 内部单连接 Mutex 只串行化本进程；外部写会与主进程写者竞争并按 SQLite 规则得到 busy/锁错误（【推断】）。只读服务应严格只读。
   - `event_retention` 会删除旧 `events`（`src/store.rs:3954-3966`），`list_events` 可能返回 `history_expired`（`:3984-3991`）；审计历史用 `state_changes` 等不被裁剪表。
   - 完整性：`load_state_with_record` 等多条 SELECT 在 `read` 闭包内未显式 `BEGIN` 只读事务（`src/store.rs:5348-5415`），在同进程 Mutex 下一致，但跨进程并发写时可能读到跨表不同时刻组合（【推断】）。【源码+推断】

8. **是否存在启动时自动迁移数据库、自动回填或修改数据的行为？**
   存在，集中在：
   - `Store::open`：`user_version < 3` 时在事务内执行 `migrate_to_v1`（建表/补列/回填 `knowledge_items`、`project_revisions`、`knowledge_revisions`/重建旧 evidence/写 `migration_anomalies`/写 `schema_migrated` state_changes）、`migrate_to_v2`（重算 `state_json` 投影）、`migrate_to_v3`（补 `kb_references` 两列），最后写 `user_version=3`（`src/store.rs:608-774,3827-3851`）。
   - `recover_startup`：`boot_recover_attempts` 将 running attempt/decision_run 标 interrupted、补 interrupted report、处理 stopping→stopped；`snapshots::reconcile_startup` 校验快照、删除 `.tmp*`/孤儿目录并把无效快照写 `invalid`；对停止/结束类问题 `revert_attempt_to_queued_for_restart`；对 running 问题 `apply_material_effects(...,0)`（更新 problem `updated_at` 等并可能 requeue waiting 任务）（`src/engine/mod.rs:593-646`、`src/store.rs:5840-6014,6441-6489`、`src/snapshots/mod.rs:1244-1352`、`src/engine/actions.rs:974-1286`）。
   - `start_workers`：Observer 首次扫描写候选/处理标记，Coordinator 首次 tick 可能 claim/转换状态，后台回填写 report fingerprints/usage（`src/engine/mod.rs:360-396,648-688`、`src/observer/mod.rs:214-224`、`src/engine/rounds.rs:340-416`）。
   - `ensure_embedding_service`：创建日志目录/追加日志/启动 Python 子进程（`src/embedding_service.rs:129-195`）。
   - `import_legacy_kb_excerpts` **不是启动自动执行**：仅 `POST /api/problems/{id}/kb-references/import-legacy` 显式触发（`src/http.rs:183-186,843-849`）；v3 迁移只加列不回填旧引用（`src/store.rs:759-774`）。【源码】

9. **如果 DSH Session 与 Baton State 不进行双向同步，会失去哪些原有能力？**
   详见 §10 表：单轮事务/幂等/stale 保护、暂停/停止与预算控制、报告只处理一次与迟到隔离、任务去重/重试/attempt 账本、隔离工作区与原子快照恢复、跨题路径隔离、Observer 候选去重/人工确认、State V2 知识修订/证据/冲突、KB 固定引用审计与撤回、历史审计 `state_changes`、费用/用量/模型重试记录、M1/M2/EC 回归保证。DSH 的 Session 历史可记录对话与工具调用，但不是这些状态机的权威来源。

10. **哪些信息必须保留在 Baton 内部，不应进入 DSH 的日志或会话历史？**
    - 凭据：`config.toml`/`model_profiles.toml` 中明文或环境变量引用的 API keys、`tools.toml`/`ssh_hosts.toml` 的 SSH 密码/密钥口令/sudo 密码/MCP `env`/`headers`、`SshRunSpec.secrets`、embedding 子进程环境（`src/tools/store.rs:1-9,164-243,844-897`、`src/config_profiles.rs:1-7,579-591`、`src/tools/ssh.rs:141-231`）。
    - 原始附件 blobs、未 `share_allowed` 的文本/摘录、工作区文件、attempt.log 原始 stdout/stderr、快照 manifest/文件、候选 flag/疑似 flag 值（`src/executor/log.rs:3-7`、`src/engine/rounds.rs:1514-1558`、`src/observer/detect.rs:1-10`）。
    - 私有标记 `private_markers`、`SharePolicy` 脱敏前后的原始值、KB 受限/撤回内容、未授权引用内容（`src/types.rs:549-560`、`src/privacy.rs:46-84`、`src/fingerprint/release.rs:663-731`）。
    - 内部状态/审计：`state_json`、`decision_runs.plan_json`、`context_digest`、完整 `state_changes`/事件/证据关系、KB 发布审批/策略文件；只暴露经过白名单、截断与脱敏的只读摘要。【源码+推断】

### 6.2 数据边界建议（供后续实施）

| 数据类别 | 所有权 | 只读 MCP 可返回 | 不应进入 DSH 日志/会话 |
|---|---|---|---|
| 附件原件/工作区/快照文件 | Baton data_dir | 素材元数据（文件名、sha256、size、kind、probe 摘要） | 原始内容、工作区路径之外的绝对路径、快照文件清单细节（除非显式脱敏） |
| 题目状态/任务/报告 | Baton SQLite | 摘要、计数、`truncated` 标记、脱敏 history digest | 原始 report 文本、candidate 值、private markers |
| KB 发布包 | KB 目录（文件） | 当前加载状态、manifest 元数据、发布版本、来源版本、引用解析状态 | 被 policy 撤回的明文、未授权引用内容、本地模型 index 原文 |
| API/SSH/MCP 凭据 | Baton 配置文件/环境 | 仅 `*_configured` 布尔与键名（如已有 API 视图） | 任何明文值、Authorization、env/header 值 |
| 模型调用/费用 | Baton usage 表 | 脱敏汇总（如需要） | API key、完整 prompt、原始响应体 |

---

## 7. 模型与配置系统审计

### 7.1 直接依赖关系

- **LLM Router 直接依赖**：`workflow/llm.rs`（`src/workflow/llm.rs:181-189,308-336`）、`dialogue/mod.rs`（`src/dialogue/mod.rs:120,571-591`）、`probe/model.rs`（`src/probe/model.rs:21,311-316,456-477`），`fingerprint/mod.rs` 用于 `Role::Embedding` 端点/定价补齐（`src/fingerprint/mod.rs:70-138,325-370`），`executor/tasks.rs` 用于 exploration/模型 Probe/远程 Probe（`src/executor/tasks.rs:18,1271-1276,2219`），`config_api.rs` 用于配置视图/测试/模型探测（`src/config_api.rs:16,189,513,1492,1645,1845,1889,1959,1998`），`config.rs::effective_router` 物化 router（`src/config.rs:2313-2450`）。
- **模型池**：没有独立 `ModelPool` 类型，池是 `PoolConfig{members: Vec<String>}`（`src/llm/mod.rs:195-199`），`resolve_target` 展开成员（`:1003-1034`）；顺序 failover、401-403 冷却 600s、截断自动提升 `max_tokens`/超时、hedge（`:34-62,807-918,1142-1146,1299-1525`）。
- **直接使用 provider 配置**：`llm/mod.rs` 解析 `ProviderConfig`/API key（`:73-84,106-151,617,1092,1571`）；`openai.rs` 仅在请求头使用 key（`src/llm/openai.rs:413-414,621-622,684-685,780-781`）；`fingerprint/mod.rs` 通过 `router.resolve_role(Role::Embedding)` 取 `member.provider` 字段补齐 legacy 配置（`src/fingerprint/mod.rs:70-105`），`fingerprint/embedding.rs` 用 `FingerprintConfig.resolved_api_key()`（`src/fingerprint/embedding.rs:506-508`）；`search/mod.rs` 用 `SearchConfig.resolved_api_key()`（`src/search/mod.rs:291-293,403-513`）；`dialogue/mod.rs` 经 router（`:571-591`）。
- **读取 API Key / 凭据的模块**：
  - `config.rs`：`try_load` 读取 `BATON_*` 环境值（`EnvValues::collect` 定义字段 `src/config.rs:754-824`，应用见 `:2051-2280`）；`resolved_api_key`（`FingerprintConfig:213`、`SearchConfig:303`、`ProviderConfig` 在 `src/llm/mod.rs:141`）。
  - `llm/mod.rs`：`resolve_api_key` 运行时读指定环境变量（`:73-84`）；`ProviderConfig::Debug` 脱敏（`:128-137`）。
  - `config_api.rs`：`build_view` 调 `resolved_api_key` 判断 `*_configured`（`:201,241,299`），不返回 key；`PUT` 写配置时把 api_key 字段序列化到 TOML（`:1170+`）；`config_profiles.rs` 读写含明文 api_key 的 `model_profiles.toml`（`:1-7,579-591,704-711`）。
  - `tools/store.rs`：读写 SSH 密码/口令、sudo 密码、MCP env/headers（`:1-9,164-243,730-897`）；`tools/ssh.rs` 读取并将秘密放入临时 askpass 环境/stdin（`:141-231`）；`tools/mcp.rs` 收集 env/headers/SSH 秘密用于 redact（`:153-177`）。
  - `embedding_service.rs`：读取 `HOME` 找 Python/venv（`:69-77`）、`config.embedding_service`；不直接读 API key（由指纹客户端读）。
- **使用全局 limits 的模块**：
  - `engine/actions.rs` 创建题目时用 `config.limits.max_cost_usd/max_wall_seconds` 作为默认预算（`:819,867-887`）；`engine/mod.rs` 的 `limit_reason/limit_info`（`:760-830+`）用于 Coordinator；`engine/rounds.rs` 用 `max_tasks_per_round`（`:690`）、`global_private_markers`（`:1514+`）、`max_rounds_per_problem`（`src/engine/mod.rs:998-1007`）；`engine` 用 `max_workers`（`:913-921`）；`report_batch_wait_ms`（`:1025`）。
  - `executor/tasks.rs`：`budget_cost_reached` 读题目预算/用量并用于外部调用前检查（`:61-70,1456,1515,1848,3766` 等）；`shell_timeout_secs`（`:561`）；`output_limit_bytes`（`:781` 与 `shell.rs`）；`probe` 配置（`:2219,2292+`）。
  - `http.rs`：`max_upload_bytes`/`max_files_per_upload` 控制上传与 body limit（`:192-203,496-545`）；`tools_api.rs` 用 `output_limit_bytes` 作为 SSH 测试输出上限（`tools_api.rs:819`）。
  - `store.rs`：`event_retention`（`:3930-3978`、`config.rs:565`）。
  - `config.rs`/`llm/mod.rs`：`model_hedge_delay_ms` 注入 `ModelRouter`（`config.rs:2450`；`llm/mod.rs:1299-1525`）。
  - `dialogue`/`search`/`probe`/`fingerprint`/`toolmanager` 自身**不读取 `AppConfig.limits`**；它们只用传入配置与调用方预算检查。【源码】
- **需要网络访问的模块**：`llm`（模型）、`dialogue`、`search`、`fingerprint`（仅 `embedding`/`local_model` 匹配；`local` 无网络）、`probe::model`（模型分析）、`tools/mcp.rs`（HTTP/SSE/stdio/ssh）、`tools/ssh.rs`（执行 ssh）、`embedding_service`（`/health` 与本地服务）、`config_api`（`/config/test`、`provider_models`）、`executor`（shell/CLI/SSH/MCP/远程探测及上述服务）、`engine` 启动 `refresh_all_mcp` 与报告指纹匹配可能触发网络、`http` 仅通过上述间接网络调用。`snapshots`、`privacy`、`probe` 确定性、`observer::detect`、`tools` 目录加载/校验不上网。
- **可以完全离线运行的模块/路径**：`probe` 确定性解析、`privacy`、`types`/`util`、`snapshots` 文件逻辑、`observer::detect`、`workflow::MockPlanner`、`workflow::validate`、`tools` 内置/CLI 配置加载与校验（`ToolManager::builtin/from_layer`）、`fingerprint` Local KB 加载/匹配与 `resolve_reference`、`store` 读/写 SQLite（本地）、`search`/`dialogue`/`llm` 的解析与 mock 测试（真实调用需网络）。【源码】

### 7.2 DSH 与 Baton 配置重叠矩阵

| 配置能力 | Baton 现状 | DSH 现状 | 重叠/建议 |
|---|---|---|---|
| provider/model catalog | `config.rs` 的 providers/models/pools/roles + `config_profiles.rs` 方案 | `llm-pi-ai`/`llm-deepseek` + 模型目录/默认模型 | **高度重叠**；若 DSH 做主 Agent，应由 DSH 持有主模型配置；Baton 只保留自己的离线指纹/可选服务配置。 |
| API key 来源与脱敏 | `api_key`/`api_key_env`、`resolve_api_key`、Debug 脱敏、`GET /api/config` 只返回 configured | `apiKeyEnv` 经 `ctx.credentials` 解析、`.credentials.yaml` 写后不读、settings/UI 脱敏、MCP 错误 redacted | 重叠；**不要**把 Baton `config.toml`/`model_profiles.toml`/`tools.toml` 中的明文秘密复制到 DSH 配置；只读插件不需要任何 API key。 |
| model failover/hedge/timeout | `ModelRouter` 顺序/冷却/截断升级/hedge | pi-ai/deepseek 适配器 retryPolicy/超时/兼容字段 | 重叠；Baton 侧只给仍需保留的离线/辅助调用使用。 |
| 上下文裁剪/压缩 | `workflow/llm.rs` 压缩 + engine 上下文裁剪（且保护 pending 证据） | compaction-basic/token-meter/tool-result-pruner | 重叠但语义不同；Baton 压缩与脱敏/审计绑定，不能只照搬 token 压缩。 |
| tools/MCP/SSH 配置 | `tools.toml`/`ssh_hosts.toml` + `tools_api` CRUD | `dsh-mcp-client` 配置、Cordis 插件、sandbox/permission presets、exec-host（实验） | 部分重叠；只读 MCP 不暴露工具写/执行接口；凭据文件留在 Baton 本地且0600。 |
| limits/预算 | `limits` + max_workers/rounds/tasks/upload/output/shell/event_retention/hedge | 权限预设、沙箱、审批、超时/输出限制（工具级） | 概念重叠但 Baton 的题级预算/轮次/并发状态机是独有；DSH 配置不能替代 Baton 预算表。 |
| profile/配置文件 | `config.toml` + `model_profiles.toml` + `tools.toml` + `ssh_hosts.toml` | profile 目录 + `cordis.patch.yml` + `--patch` + `$DSH_HOME/cordis.patch.yml` | 两套配置可并存但需明确所有权；不要把 Baton 秘密文件复制为 DSH patch。 |

### 7.3 凭据边界（审计结论）

- `config.toml` 可存直接 `api_key`，`model_profiles.toml` 可含 `api_key`/`api_key_env`（`src/config_profiles.rs:1-7,109-145,579-591`）；`tools.toml`/`ssh_hosts.toml` 可含 SSH 密码/口令/sudo 密码/MCP env/headers（`src/tools/store.rs:1-9,164-243`）。以上文件由代码以 0600 原子写（`src/tools/store.rs:844-897`、`src/config_profiles.rs:666-711`、`src/config_api.rs:1439-1485`），但仍是明文（【推断】同用户可读）。
- `GET /api/config`、`GET /api/tools`、`GET /api/ssh-hosts`、`GET /api/mcp-servers`、导出与错误信息不返回明文密钥（`src/config_api.rs:188-335`、`src/tools_api.rs:515-531,938-941,1225-1295`）；`ProviderConfig`/配置结构体 Debug 对 api_key 打 `[REDACTED]`（`src/llm/mod.rs:128-137`、`src/config.rs:63-66,159-166,268-282,347-356`）。**但** `SshHostConfig`/`McpServerConfig`/`SshRunSpec` 派生 Debug 无自定义脱敏（`src/tools/store.rs:199-243`、`src/tools/ssh.rs:86-97`），属潜在泄露面（【推断】）。
- **只读 MCP/插件不要读取或序列化这些结构**；配置读取仅需 `FingerprintConfig` 的 `kb_path/mode/kb_share_allowed` 等公开字段。若 DSH 会话中需要使用 Baton 服务，凭据应只由 Baton 进程在本地持有；DSH 的 `.credentials.yaml` 与 Baton 配置是两套，不应互相复制。

---

## 8. MCP 通用只读兼容性评估

### 8.1 建议暴露的只读数据面（不实现 execute）

> 以下仅为审计建议，**本轮未实现任何接口**；均不包含 shell、SSH、执行、探测、任意文件读取。

| 候选工具 | 数据来源 | 依赖/初始化 | 输入 | 返回语义 | 权限/安全 |
|---|---|---|---|---|---|
| `baton_kb_status` | `release.rs` 来源解析 + `local.rs` 加载（或 `FingerprintService::kb_load_status` 需先本地加载） | 仅 `FingerprintConfig` + 文件系统；不启动模型/DB；**不调用** `test_connection` | 无（或 config 路径由启动参数固定） | `state`（`not_loaded`/`legacy_file`/`legacy_embedded`/`release`/`error`）、configured/actual path、catalog_id、release_id、policy_version、entries、kb_sha256、external_share_allowed、revoked_count、error、loaded_at；`not_loaded` 与 `error` 明确区分 | 只读配置路径；不返回条目正文；对路径/配置做白名单 |
| `baton_kb_release_metadata` | `CURRENT`/manifest/APPROVED/policy（记录解析） | 仅文件读取与哈希校验；无 DB/网络 | 无固定参数（或显式 `manifest_path` 限制在配置的 KB 根内） | `release_id`、`catalog_id`、`policy_version`、`kb_sha256`、`entries_count`、`previous_release_id`、`created_at`、`external_share_allowed`、`approved_by/scope`（若公开类型补字段）、文件成员清单（不含正文）；无效 manifest/未批准返回 `error` 码与原因 | 路径规范化，拒绝绝对路径/`..`；不读取 `~/.ssh`/配置文件之外路径 |
| `baton_kb_documents` | `local::parse_kb_str` 解析当前 KB（过滤 revoked 后） | 仅文件读取；无模型/DB/网络 | 可选 `query`（本地关键词过滤）、`limit`、`cursor` | 每项 `kb_id`、`title`、`summary`、`source`、`keywords`、固定身份（若发布包）、`revoked` 标记；统一 `truncated`/`next_cursor`/`total` | 最多返回白名单字段；不返回内部 identity 私有字段；限制条数与字符数 |
| `baton_kb_sources` | manifest `files`/`previous_release_id`/`release_id`/`catalog_id` + `kb_meta` 固定身份（若公开） | 仅文件解析 | `kb_id` 或 `release_id` | 来源列表（URL/source 字符串）、版本号、内容哈希、发布版本；未知字段标 unknown | 不访问外部 URL，不返回正文全文 |
| `baton_kb_resolve_reference` | SQLite `kb_references`（只读连接取指定 problem/ref）+ `resolve_reference` | 只读 SQLite + KB 文件读取；无网络/模型；不写 `state_changes` | `problem_id`、`ref_id`（或显式 `KbReferenceView` 字段） | `KbReferenceResolution`（`available`/`excerpt_only`/`legacy_unresolved`/`missing`/`withdrawn`/`forbidden`、kb_id/release_id/revision/content/note） | 调用方必须做授权；MCP 层由服务配置决定 `authorized`（默认 false，或按调用方已认证会话映射）；问题存在性/授权校验，防止跨题读取 |
| `baton_history_summary` | 只读 SQLite：`problems`、`tasks`、`reports` digest、`candidates` 计数、`state_changes`、`kb_references` 摘要 | 只读 SQLite；无网络/模型；不启动 AppState | `problem_id`（必填）、可选 `after_change_seq`/`limit` | 脱敏后的题目摘要/状态/计数/最近变更摘要（可复用 `ProblemSummaryView`、`StateChangesResponse` 的脱敏子集）；`truncated`/`total`/`as_of` | 不返回原始 report/候选值/private markers；先应用 `privacy::sanitize_text`（需问题策略或全局配置，注意策略读取本身只读） |

> 不提供：通用 `execute`、shell、SSH、远程探测、任意文件读取、原始附件内容、配置写入、工具 CRUD、模型调用/嵌入/对话/搜索主动请求。

### 8.2 边界逐项评估

| 边界 | 结论/风险 | 源码依据与建议 |
|---|---|---|
| JSON 数据结构兼容性 | **可复用但需新增 DTO 白名单**。现有 `KbLoadStatus`/`KbReferenceView`/`KbReferenceResolution`/`ProblemSummaryView`/`StateChangesResponse` 均为 serde 类型，字段默认/可选处理明确；但 `release`/`local` 的关键类型未公开，且 `KbEntry` 为 `pub(super)`。`AppError` 统一 `{error:{code,message,details?}}`，`ModuleStatus` 有空结果 `no_match` 与失败 `unconfigured/timeout/error` 区分。 | 新增 MCP DTO（不修改现有类型序列化）；固定 `schema_version`；对枚举/未知字段做兼容设计；MCP 错误码映射 `AppError.code` + `ModuleStatus`，不要把异常变成空数组。`src/types.rs:312-333`、`src/error.rs:85-100`、`src/fingerprint/release.rs:26-52`。 |
| stdio 标准输出与日志冲突 | **高风险，必须隔离**。`main.rs:37-45` 的 `init_logging` 使用 `tracing_subscriber::fmt()` 默认 writer（**stdout**），`main` 还使用 `println!` 输出启动信息（`:132-139`）；MCP stdio 要求 stdout 只输出 JSON-RPC 报文。 | 新子命令独立初始化日志为 **stderr**（`.with_writer(std::io::stderr)`），禁止任何 `println!`/默认 subscriber 写 stdout；错误/诊断全部 stderr；单测断言 stdout 每行是合法 JSON-RPC。参考 `src/main.rs:37-45,96-140`。 |
| 初始化副作用 | **必须避免 `AppState::start`/`Store::open`**：否则会建目录/锁/迁移/SQLite 写、启动循环/回填、MCP 刷新、恢复写入；`Store::open` 还会 chmod。KB 纯读路径无写，但 `FingerprintService::test_connection` 在 embedding/local_model 会联网，`local_model` 会发查询；`resolve_reference` 只读文件。 | 新增只读初始化：解析配置（只读）→ 只读打开 `baton.db`（若工具需要 SQLite）→ 读取 KB 元数据（若需要）。不调用 `ensure_embedding_service`、`refresh_all_mcp`、`recover_startup`、`FingerprintService::test_connection`。`src/engine/mod.rs:281-357`、`src/store.rs:3793-3864`、`src/fingerprint/mod.rs:275-372`、`src/fingerprint/release.rs:663-805`。 |
| 生命周期与退出清理 | MCP stdio 服务器由 DSH 生命周期 spawn/stop（`dsh-mcp-client` 对 stdio 先临时探测进程再启动实际服务，README `:185-187`；断线重连/退出 dispose）。服务端应保持单进程只读、无后台线程/无子进程/无锁文件，收到 EOF/退出信号立即退出；不注册信号处理器抢占 stdout。 | 使用简单同步/异步 stdin 循环；无背景任务；不创建临时文件；DB 连接关闭即释放；不写 PID 锁；错误时向 stderr 输出并返回非零退出（如果启动失败）。 |
| 数据访问权限 | **没有内置用户/会话 ACL**：HTTP `resolve_reference` 固定 `authorized=true`（`src/http.rs:851-868`），只有 `local_request_guard` 回环限制（`:273-322`）；`kb_references` 无 per-user ACL；`KbReferenceResolution.status=forbidden` 仅由调用方传 `authorized=false` 触发（`src/fingerprint/release.rs:669-680`）。 | 只读 MCP 运行在本机 stdio/由 DSH 会话拉起，必须由宿主/服务配置显式决定可读的 `data_dir`/KB 根；跨题读取一律先校验 `problem_id` 存在且引用属于该题；授权默认保守（无认证时只返回非敏感聚合/状态，不返回引用正文，或仅返回 `authorized=false` 的 `forbidden`）。不要把 HTTP 的 `true` 直接复制到外部宿主。 |
| 错误状态与空结果区分 | 现有模块设计已区分：`ModuleStatus::NoMatch` 正常空结果，`Unconfigured/Timeout/Error` 失败（`src/types.rs:312-333`）；KB `state` 区分 `not_loaded/legacy_file/legacy_embedded/release/error`（`src/fingerprint/release.rs:19-23`）；`FingerprintResult.failure` 保留 status/error。历史引用状态区分 `available/excerpt_only/legacy_unresolved/missing/withdrawn/forbidden`（`src/types.rs:1165-1189`）。 | MCP 工具输出必须结构化返回 `{ok:false, status/code, error, ...}` 而不是空列表；正常无结果显示 `status: no_match` 且 `candidates: []`；不要把 `not_loaded` 报成空 KB，不要把 `error` 报成无结果。 |
| 结果大小与截断标记 | 现有读取接口部分已有上限：`list_state_changes` limit clamp 1..200 并返回 `total/returned/truncated`（`src/store.rs:4708-4712,4760-4775`）；`list_problem_summaries` 截断 `target_preview` 100 字符（`:5455-5462`）；KB `KbReferenceView` 有 `truncated`/`display_excerpt`（`src/types.rs:1125-1151`）；`detect.rs` 摘录最多 300 字符（`src/observer/detect.rs:17-24`）；但并非所有接口都有统一字节上限。 | MCP 层统一加字符/条目/字节上限与 `truncated`/`total`/`returned`，不得截断 JSON 报文；使用流式/分块只在协议支持时；超限返回明确截断标记，不静默丢数据。 |
| 敏感字段泄露风险 | 现有 Store 返回的 `StateChangeView.reason`、`ProblemSummaryView.title/target_preview`、`ReportView`（如果直接暴露）可能含未脱敏文本；`privacy::sanitize_text` 需明确 `SharePolicy`；KB 撤回内容在 `withdrawn` + 授权时仍可能返回归档/摘要（`release.rs:703-731`）；`Store` 不含自动输出级脱敏。`SshHostConfig` 等 Debug 有泄露面。 | MCP 不返回原始 `ReportView`/`candidate` 值/完整 `state_changes.reason`；只返回白名单聚合与经 `sanitize_text` 的字段；对 `withdrawn` 内容按授权决定是否返回摘要；错误消息不含路径/密钥/原始查询；日志不写请求/响应正文。 |
| 不同 Session 之间的数据隔离 | Baton `Store`/KB 本身是本地单实例，无会话隔离概念；`problem_id` 是唯一逻辑分区；HTTP 无鉴权；DSH 多 Session 会共享同一只读 MCP 进程或按需 spawn。 | 若一个 MCP 进程服务多个 DSH Session，应在工具参数强制 `problem_id` 并做归属校验（problem/ref 存在且匹配），但不把它当作用户认证；敏感数据默认不跨题/不返回正文。若需要真正会话隔离，应由 DSH 侧为不同 profile/workspace 启动不同 `baton mcp-readonly` 实例并限制可访问 `data_dir`/KB 根（**待确认** DSH 是否按 session 隔离 MCP 子进程；本机 `dsh-mcp-client` 在同一注册作用域共享 server，独立 agent 作用域可复用相同 namespace 但传输隔离，见 `N/dsh-mcp-client/README.zh.md`）。 |

---

## 9. Knowledge Base V2 独立性审计

| 检查项 | 结论 | 证据与说明 |
|---|---|---|
| 是否能够独立加载知识库发布包 | **可以** | `release::resolve_source` + `local::load_kb` 仅需 `FingerprintConfig` 与文件；`FingerprintService::new(&config)` 构造无副作用；`local` 模式 `test_connection` 或 `match_*` 可触发加载且无网络。测试：`src/fingerprint/tests.rs:3266-3417`、`tests/kb_v2_acceptance.rs:455-500`。但 `release`/`local` 模块私有限制公开调用，需要新增只读入口或同 crate 内调用。 |
| 是否必须依赖 `problem_id` | **否（KB 加载/来源/校验）**；工程侧历史引用读取需要 | `resolve_source`/`load_kb`/`match_*`/`resolve_reference` 不读取 `problem_id`；`Store::list_kb_references`/`kb_reference_audit`/`resolve_kb_reference` 要求 `problem_id` 且题目存在（`src/store.rs:4824-4873,4992-5083`、`src/http.rs:851-868`）。 |
| 是否必须创建 `AppState` | **否** | `FingerprintService`/release/local/resolve_reference/Store（若新增只读构造）均不依赖 `AppState`；HTTP KB 端点才需要 AppState（`src/http.rs:420-423,836-884`）。 |
| 是否能够只读查询知识库状态 | **可以，但需触发本地加载** | `kb_load_status()` 在首次加载前返回 `not_loaded`（`src/fingerprint/mod.rs:190-201`）；`FingerprintService::test_connection` 在 `Local` 模式读取并校验 KB、无网络（`:282-295`）；`Embedding/LocalModel` 分支会联网，不能用于纯只读状态。更干净的做法是新增只读 `snapshot_status` 调用 `release::resolve_source`/`local::load_kb`（当前私有）。 |
| 是否能够查询版本、来源及历史引用 | **部分可以** | 当前状态暴露 `catalog_id/release_id/policy_version/kb_sha256/entries/revoked_count/external_share_allowed/error/loaded_at`（`release.rs:26-52,393-407`）；manifest 有 `previous_release_id/created_at/files`（`:63-79`）但未通过公共 API 暴露类型。历史引用来自 SQLite `kb_references`（需 problem_id）与归档发布包（`resolve_reference`，`release.rs:663-805`）。**没有**“列出所有已批准发布版本/所有文档”的公共 API；`scripts/knowledge/release_tool.py` 可离线做 status/校验但依赖治理目录或文件。 |
| 是否可以独立校验 manifest 和 policy | **可以（源码内部）** | `read_manifest` 必填字段/自哈希（`release.rs:235-258`）、`validate_approval`（APPROVED.json 匹配 release/manifest hash、`approved_by` 非空、`approved_scope` 含 `local_reference`；`:260-290`）、`resolve_source` 校验 `kb_sha256`/`files` 哈希/条目数（`:325-415`、`local.rs:90-96`）、`find_policy` 读取 policy/撤回（`:292-314`）、`load_kb` 过滤撤回与剥离伪造 `kb_meta`（`local.rs:98-132`）。公开类型/函数不足，需暴露只读 API 或复用 Python `release_tool.py::validate_release_dir`。 |
| 是否可以区分旧库、内嵌库与发布包 | **可以** | `KbLoadStatus.state` 五态（`release.rs:19-23`）；`release_manifest_path` 优先识别目录 `CURRENT`/`manifest.json`/直接 `.json`，错误 `.json` 不静默回退 JSONL（`:183-233`）；文件存在→`legacy_file`；仅默认路径缺失且 `allows_embedded_fallback`→`legacy_embedded`（`release.rs:453-476`、`local.rs:160-168`）；自定义路径缺失→`error`。 |
| 是否能够在不启动模型服务时读取元数据 | **可以（但要避开 `test_connection` 的非 Local 分支与 `AppState`）** | 文件解析/哈希/manifest/approval/policy/local KB 加载均不调用模型；`FingerprintService::new` 不启动 embedding 子进程；`local_model` index 解析也不联网，但 `match_*`/`test_connection` 会发请求（`src/fingerprint/mod.rs:275-372`、`local_model.rs:411-424`）。不调用 `AppState::ensure_embedding_service` 即可不启动 Python 子进程。 |
| 是否存在隐式外发数据的行为 | **有条件的显式外发，并非加载时隐式** | `local` 模式无网络；`embedding` 在 `outbound_allowed` 为真时发送 query + 全部 KB 条目（需 `kb_share_allowed` && manifest `external_share_allowed` && policy 允许，`release.rs:383-385`、`embedding.rs:489-520`）；**`local_model` 例外**：不检查 `kb_share_allowed`/`outbound_allowed`，不强制 loopback，发送 query（包含脱敏后的 `local_text`，即使 `share_allowed=false`；`local_model.rs:209-216,411-424`）。KB 加载/状态/`resolve_reference` 本身无外发。 |
| 是否能够在外部宿主调用时继续执行原有访问权限和撤回策略 | **部分可以，需宿主补齐** | `resolve_reference` 可复用当前 `policy.json` 撤回（`kb_id`/`kb_id@rev`/`kb_id@rrev`，`release.rs:599-619,647-659,703-731`）与归档发布包校验，且不替换版本（`:663-805`）；加载时过滤撤回（`local.rs:98-116`）。但 `authorized` 只是单个 bool，HTTP 固定传 `true`（`src/http.rs:863-867`），无用户/会话身份、跨题校验或 policy 签名/单调版本强制（`current_policy_revoked_ids` 只读首个找到的 policy，`release.rs:599-619`,`309-313`）。外部宿主必须自行定义授权来源、题目隔离、policy 可信度/新鲜度与审计落盘；不能把 `authorized=true` 当默认值。 |
| 注意：`local_model` 外发边界 | **源码确认风险点** | 注释说明本地模型可能读取未共享 `local_text`；`build_local_model_query_text` 强制 `share_allowed=true` 并依赖调用方确保端点在本地（`local_model.rs:209-216`），但 `match_local_model*` 未检查 `outbound_allowed` 或 loopback，`base_url` 可指向任意地址。只读 MCP 若暴露匹配能力必须为此加显式限制/确认。 |
| 注意：策略/媒体文件边界 | **源码确认** | `find_policy`/`current_policy_revoked_ids` 会向上查找 `policy.json`（`release.rs:292-314,599-619`），`archive_release_dir` 会在 `kb_path` 所在目录/父/祖父/曾祖父找 `releases/<id>`（`:569-597`）；外部宿主应把 KB 根固定在受控目录，避免指向不信任目录。`resolve_reference` 对 `authorized=false` 返回 `forbidden` 且 `kb_id/content=None`（`:669-680`）。 |

## 10. 原有能力损失清单

前提：DSH 接管新会话/主 Agent，旧 Baton 进程仍可由 Baton State 管理；若 DSH Session 与 Baton State **不做双向同步**（即 DSH 的对话/工具历史不写回 Baton 的 problem/task/attempt/report/state），则：

| 原有能力 | 不双向同步后的状态 | 源码依据 |
|---|---|---|
| 单轮事务提交与 stale 丢弃（目标修订/control_epoch 变化时旧答复无效） | 丢失（除非 DSH 工具层仍调用 Baton 引擎 API 或保留 Baton Planner/commit 路径） | `src/engine/rounds.rs:588-681,1786-1876` |
| 报告/消息只处理一次、幂等 request、`decision_runs` 审计 | 丢失在常见 Agent 会话中（DSH 会话日志可重放，但语义不同） | `src/engine/rounds.rs:1878-1890`、`src/store.rs:4104-4284`、`tests/ec04_idempotency.rs` |
| 人类暂停/继续/停止、取消 running/queued、预算与时间限额 | 丢失或需在 DSH 侧重做（DSH 有审批/权限，但没有 Baton 的题级预算/暂停状态机） | `src/engine/actions.rs:1965-2490`、`src/engine/mod.rs:869-1088,1142-1294` |
| 任务去重、attempt 重试、迟到旧报告隔离、`late` 标记 | 丢失（DSH 工具调用不等价于 Baton task/attempt 身份） | `src/store.rs:6042-6489`、`tests/ec02_missing.rs`、`tests/m2_recovery.rs` |
| 每 attempt 隔离工作区、只读原件/副本、原子快照与恢复、跨题快照拒绝 | 需在 DSH 侧用 sandbox/worktree 重新实现；Baton 已有 `snapshots`/`prepare` 路径校验不自动生效 | `src/executor/prepare.rs:45-263`、`src/snapshots/mod.rs:330-1352`、`tests/m2_concurrency.rs`、`tests/m2_recovery.rs` |
| Observer 独立扫描、候选去重/合并来源、人工确认/排除、不自动提交 | 丢失（DSH 会话/UI 可展示，但没有 candidates/candidate_events 状态与去重规则；需人工确认语义） | `src/observer/mod.rs:95-224`、`src/store.rs:5479-5833`、`tests/ec06_candidates.rs` |
| State V2 事实/假设/排除/claims、知识修订/替代/撤回、证据绑定与冲突标记 | 丢失（DSH 会话摘要不能替代不可变修订/证据关系） | `src/workflow/llm.rs:308-336`、`src/engine/rounds.rs:1786-2266`、`src/store.rs` knowledge 表、`tests/state_v2.rs`、`tests/conflict_claims.rs` |
| KB 固定版本引用（returned/prepared/presented/cited 审计）与撤回/审批策略 | 丢失（若只让 DSH 记录文本引用，无 `kb_references` 固定身份与 release 归档校验） | `src/store.rs:4794-5083`、`src/fingerprint/release.rs:325-415,663-805`、`tests/kb_v2_acceptance.rs` |
| 持久历史审计 `state_changes`、项目修订、事件去重/断线补取 | 丢失（DSH Session 日志与 Baton `state_changes`/events 不同；刷新页面不重复派发等约束不自动成立） | `src/store.rs:278-301,400-408,4701-4784`、`tests/ec16_18_lifecycle.rs` |
| 用量/费用记录、模型自动重试/失败诊断 | DSH 有自己的模型用量，但不写入 Baton usage/budget；Baton 的 `ModelAttempt`/成本记录丢失 | `src/engine/rounds.rs:2377-2639`、`src/store.rs:4507-4525`、`tests/usage_budget.rs`、`tests/auto_retry.rs` |
| M1/M2/EC 验收语义 | 仅当 DSH 链路不替换/破坏现有引擎与路由时保留；若替换主循环，既有 342 个左右测试的语义大部分不再适用（本轮未重跑） | `docs/ACCEPTANCE.md`（文档记录 342 passed，2026-12-19；本轮未验证）、`tests/` |
| 不自动提交 Flag/候选只作提示、私有标记与外发脱敏 | 若不接 Baton Observer/SharePolicy，可能在 DSH 会话/工具结果中保留原文并外发；DSH 凭据脱敏不覆盖候选/private markers | `src/privacy.rs:46-110`、`src/observer/mod.rs`、`src/workflow/llm.rs:1340-1342` |

**保留原项目可避免立即损失**：只要不删除/不改写已有 Baton 代码与数据，上述能力可通过运行旧 Baton 服务继续使用；只读 MCP 只是额外增加数据查询，不改变这些能力。

---

## 11. 兼容性与回归

### 11.1 静态检查结论（本轮未运行构建/测试）

| 检查项 | 仅新增本报告时 | 若按 §12 增量实现只读 MCP（不修改现有路径） | 源码/依据 |
|---|---|---|---|
| `cargo build` | 不受影响 | 不新增依赖（仅用已有 `serde_json`/`tokio`/`rusqlite`/`clap`）；新增独立 `src/` 模块或 bin 可独立编译 | `Cargo.toml:1-38`；当前依赖无 MCP 协议库，建议手写 JSON-RPC 或评估新增依赖（【待确认】） |
| `cargo test` | 不受影响（本轮未运行） | 现有测试调用 public API/`AppState`/`http` 不变；新增独立集成测试不会触碰 `tests/common` 副作用；需保持 `lib.rs` 现有 `pub mod` 集合不变 | `src/lib.rs:13-35`、`tests/common/mod.rs:10-14,1038-1143` |
| M1 离线演示（`cargo run -- --demo`） | 不受影响 | 入口在 `main.rs` 的 `--demo` 分支，若新增子命令只走独立 `match` 分支，不改原分支 | `src/main.rs:24-90`、`src/demo.rs:138-482` |
| M2/EC 测试语义 | 不受影响 | 不改 `Store` schema/迁移/`AppState::start`/`http::router` 即可保持；不要修改 `Store::open` 默认行为（只新增 `open_read_only`） | `tests/` 全量（含 `m2_*`、`ec*`、`kb_v2_acceptance.rs` 等） |
| 旧数据库迁移 | 不受影响 | 不触碰 `SCHEMA_VERSION=3` 与 `migrate_to_v1/v2/v3`；只读连接拒绝迁移；不要改变已有的 `Store::open` 自动迁移路径 | `src/store.rs:589,608-774,3827-3851` |
| WebUI | 不受影响 | 不改 `web/`、不改 `/api` 既有路由/JSON 响应；只读 MCP 独立于 HTTP | `src/http.rs:33-208`、`web/app.js:27,200-201,855-898` |
| 现有 HTTP API | 不受影响 | 不新增/修改既有路由；若未来增加路由只放在独立 handler 且不改旧响应字段 | `src/http.rs:61-208` |
| 原有配置文件 | 不受影响 | 不写 `config.toml`/`model_profiles.toml`/`tools.toml`/`ssh_hosts.toml`；只读 MCP 只解析配置，不修改 | `src/config.rs:2051-2066`、`src/config_api.rs:1439-1485`、`src/config_profiles.rs:666-711`、`src/tools/store.rs:844-897` |
| 重复依赖 | 不受影响 | 避免引入第二个 SQLite/HTTP/MCP 重依赖；复用 `rusqlite`、`serde_json`、`tokio`、`clap`；如需完整 MCP 客户端库需人工批准 | `Cargo.toml` |
| 现有服务初始化副作用 | 不受影响 | 新只读入口必须**不调用** `AppState::start`/`Store::open`/`ensure_embedding_service`/`refresh_all_mcp`/`recover_startup`；否则会与运行中的 Baton 抢锁/触发迁移/写库，并违反“不启动服务” | `src/engine/mod.rs:281-396,593-646`、`src/store.rs:3793-3864`、`src/embedding_service.rs:129-195` |

### 11.2 当前仓库的已知状态与风险

- **已知待修**：`README.md:106-107` 明确“待完成：现在需要修复的工具层和指纹匹配层”；本次审计发现工具层配置/校验与指纹 KB 逻辑已有大量实现与测试，但不应假设所有缺陷已修完；兼容性验证需要实际运行测试（本轮按用户要求只做静态审计，未执行）。
- **文档基线**：`docs/ACCEPTANCE.md` 记录 2026-12-19 的工程检查为 `cargo fmt --check` 通过、`cargo clippy -D warnings` 通过、`cargo test` **342 passed**、M1 PASS。**这是历史文档记录，不是本轮实测**；本轮未运行这些检查。
- **现有测试对启动副作用敏感**：`tests/common/mod.rs:1038-1143` 的 `TestApp` 使用真实 `AppState::start`（tempdir、SQLite、`.baton.lock`、后台 loop、MCP discovery）。新增只读进程测试应使用独立临时目录/只读 fixture，避免同目录锁冲突或数据库迁移副作用。
- **新增公开 API 的兼容风险**：`fingerprint/mod.rs:25-27` 私有 `mod release;` 只重导出两个项；把 `KbReleaseManifest`/`KbEntry` 等改为 `pub` 需谨慎命名并保持现有导出不变（可新增 `pub use` 而不破坏）。`types.rs` 的既有结构如加字段会影响 serde/测试；建议新增独立 DTO。
- **凭据/日志泄露风险**：`main.rs:37-45` 默认 tracing writer 为 stdout；若复用 `baton` 二进制做 MCP 子命令必须改 stderr（见 §8.2）。`SshHostConfig`/`McpServerConfig`/`SshRunSpec` 的 `Debug` 未脱敏；任何新模块不得 `Debug`/序列化这些结构。
- **DSH 侧风险**：本机 `headless/cordis.patch.yml` 当前启用 `credentials` 且配置了 provider（未读取值）；若新增 MCP client patch，需避免把 Baton 密钥/SSH 配置写入 DSH patch；MCP `env` 会清洗敏感环境变量但显式配置的 `env` 会原样进入子进程（`N/dsh-mcp-client/README.zh.md:55-63,185-187`），只读服务不需要任何凭据环境变量。
- **DSH 权限模型边界**：`fs-sandbox` 只管写入不管读取（`N/dsh-fs-sandbox/README.zh.md`）；`dsh-sandbox-local` 主要限制文件/进程效果，网络不在其词汇内（`D/docs/subsystems/sandbox.zh.md:5,11-23`）；因此 DSH 侧权限预设不能替代 Baton 的外发策略/KB 撤回策略，需在只读服务内部自行保证。**【推断】**。

### 11.3 回归实施约束（若后续开发）

1. 不修改 `Store::open`、`SCHEMA_VERSION`、`migrate_to_v*`、`AppState::start` 的现有行为；只读入口单独实现。
2. 不修改 `src/lib.rs` 现有 `pub mod` 列表与模块路径；只新增公开项/模块，不改既有函数签名与返回 JSON。
3. 不修改 `http::router` 路由与 `web/`；不动 `tests/common/mod.rs` 与现有测试断言。
4. 凭据不在新代码中读取/打印；只读配置加载只取必要字段，日志全部 stderr。
5. 新增测试单独文件（如 `tests/mcp_readonly.rs`），使用 `TempDir` + 本地 fixture，不启动 `AppState`、不访问真实网络；为 DSH 侧集成另写离线校验脚本/说明。

---

## 12. 工作量评估

> 以下为静态估算（人日/代码行），未实施；用于比较方案而非承诺。

| 方案 | 改动范围 | 估算代码量 | 风险/依赖 | 结论 |
|---|---|---|---|---|
| **A. 最小只读 stdio MCP 子命令（推荐）** | ① 新增 `src/mcp_readonly.rs`（或 `src/bin/baton-mcp.rs`）：JSON-RPC stdio、6 个只读工具、错误/大小限制、stderr 日志；② `Store::open_read_only`（新增，不改原 `open`）；③ `fingerprint` 新增只读公开函数/快照 DTO（复用 release/local，避免网络）；④ 新增 `README`/profile patch/skill 文档与集成测试 | 约 500–900 行 Rust + 250–450 行测试/文档；**不改现有调用路径** | 低-中；需保持 KB 私有类型不破坏，需处理 SQLite WAL 只读并发（【待确认】实际环境验证） | 与“保留 Rust 数据资产 + 只读 MCP”目标最匹配；可先只实现 KB 三工具，再扩展历史引用/摘要 |
| **B. 复用现有 HTTP API 做只读代理** | 包一层 MCP client 或 DSH 直连 HTTP；需要 `AppState::start` 常驻 Baton 服务，或新增只读 HTTP 模式（改动启动路径） | 200–500 行（客户端）+ 启动/部署文档；若只读模式需改 engine/http | 中-高：现有 HTTP 无只读模式；启动会抢锁/迁移/启后台；跨进程需管理生命周期；若复用运行中服务则依赖它已启动且可写 | 可作为短期桥接，但**不满足“独立只读、零副作用”**；不推荐作为长期边界 |
| **C. 把工具/指纹/对话层改写成 Cordis/TS 插件** | 重写 Rust 模块为 TS：KB 解析/校验/引用、工具配置、对话/搜索/隐私、测试；或将其缩为 MCP 客户端 | 数千行 TS + 重维护两套实现；需 Cordis/DSH 版本适配 | 高；丢失现有 340+ 测试与 Rust 数据治理实现；工作量大 | **不推荐**（与用户“保留 Rust 代码及数据资产、减少重复开发”目标冲突） |
| **D. 把 Workflow/Engine/Executor 整体迁入 DSH** | 重做状态机、快照、隔离、Observer、预算/暂停/停止/幂等，或放弃这些能力 | 极高；现有验收体系需重写 | 极高；核心不变量与数据迁移风险 | 仅作为彻底改架构的选项；不属于 Baton Lite 最小移植 |

### 12.1 方案 A 的模块级估算

| 工作项 | 涉及文件 | 预计改动 | 前置依赖 |
|---|---|---|---|
| 只读 SQLite 打开 | `src/store.rs`（新增 `open_read_only`/连接辅助） | +40–80 行；不改 `open`/迁移 | 接口契约确认（允许哪些表/方法） |
| KB 只读快照/条目 API | `src/fingerprint/mod.rs`、`release.rs`、`local.rs`（新增 `pub` 函数/DTO，复用私有解析） | +120–200 行；暴露 manifest/policy/条目/状态，不调用 `match_*` | KB 字段边界与授权策略确认 |
| 历史引用只读查询 | `src/store.rs` 现有 SELECT 方法包装（不改 SQL） | +60–120 行（白名单、limit、脱敏） | `open_read_only`、问题/引用归属校验 |
| MCP stdio 服务 | 新模块/新 bin；JSON-RPC 解析、工具 schema、错误映射、stderr 日志、上限 | +200–350 行 | 工具 DTO 契约；无新依赖实现 |
| DSH 侧配置/说明 | 仓库 `examples`/文档或 `~/.dsh/profiles/.../cordis.patch.yml`（**实施时另行生成，不在本审计中修改**） | 约 50–150 行 YAML/Markdown | DSH 版本/安装路径确认 |
| 测试 | 新 `tests/mcp_readonly.rs` + KB fixture；只读打开/错误空结果/截断/无 stdout 污染/不启 AppState | +250–450 行 | 上述实现 |
| 回归验证 | `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`cargo run -- --demo`、`--acceptance`（实施阶段运行） | 运行成本 | 现有测试环境（sh/python3/tempdir） |

---

## 13. 可以并行处理的工作

前提：先冻结接口契约与文件边界，避免多人改共享文件；以下均可在 §12 方案 A 下并行：

1. **只读 SQLite 入口**（文件范围：`src/store.rs` 新增函数 + 单测）：实现 `open_read_only`、只读连接辅助、拒绝写、缺失 DB 错误；不改 `Store::open`/schema。可由一人独占 `src/store.rs`。
2. **KB 只读 API**（文件范围：`src/fingerprint/release.rs`、`local.rs`、`mod.rs` 的增量公开函数 + 单测）：暴露 `snapshot_status`/文档条目/来源/发布元数据/`resolve_reference` 包装；不触碰 `match_*` 外发路径。可与工作 1 并行。
3. **MCP 协议层**（文件范围：新 `src/mcp_readonly.rs` 或 `src/bin/baton-mcp.rs` + 协议单测）：定义 JSON-RPC 请求/响应、工具 schema、stderr 日志、错误码、大小/截断标记、stdin EOF 退出；工具实现先用 trait/接口桩，依赖 1/2 的接口签名而非实现。
4. **DSH 侧 profile/skill 文档与离线验证脚本**（文件范围：文档/脚本；不改业务源码与 Baton 配置）：准备 `cordis.patch.yml` 示例（`dsh-mcp-client` stdio 条目）、skill 说明（只读边界、工具列表、不出现凭据）、`dsh --profile ... --dump-config` 离线验证步骤。
5. **只读安全/契约测试**（文件范围：新 `tests/mcp_readonly.rs` + KB fixture 生成代码）：准备未配置/旧库/内嵌/发布包/损坏 manifest/未批准/撤回/跨题引用/空结果/截断/SQLite 不存在/只读不写等 fixture 与断言；测试不启动 AppState、不访问公网。
6. **文档与决策清单**（文件范围：本报告之外的独立设计文档，若需要）：整理 MCP 工具 JSON schema、错误码表、数据边界与“哪些查询允许返回”白名单，供评审。

**不得并行触碰的共享文件**：`Cargo.toml`/`Cargo.lock`、`src/main.rs`（子命令接入点）、`src/lib.rs`（模块导出），以及 `src/config.rs`/`src/types.rs`（若需要新增共享类型）。按项目约定，指定一人合并这些文件；如需新增共享 DTO，先定义在独立模块再由主合并者导出。

---

## 14. 必须按顺序处理的工作

1. **冻结范围与接口契约**：确定只读 MCP 工具名单（建议从 `baton_kb_status`/`baton_kb_release_metadata`/`baton_kb_documents` 开始）、每个工具的输入输出字段、错误码、`truncated/total`、授权默认值；决定是否允许任何匹配/模型/对话能力（默认否）。产出接口契约，所有并行工作按此实现。
2. **确定状态与配置边界**：明确只读服务可访问的 `data_dir`/`kb_path`/`config` 路径，禁止读取 `tools.toml`/`ssh_hosts.toml`/`model_profiles.toml` 的敏感字段；确定若 `problem_id` 被请求时的归属校验规则与无认证时的默认策略（§6.2、§8.2）。
3. **实现只读 SQLite 打开（若使用 SQLite 工具）并验证不写库**：`open_read_only` 不得建目录/chmod/迁移/设 WAL；在临时库 + 运行中只读场景下验证（实施阶段）；此步必须先于历史摘要/引用工具。
4. **实现 KB 只读公开 API 并验证不触发网络/模型**：复用 `release.rs`/`local.rs` 校验、状态、entries；禁止调用 `FingerprintService::test_connection` 非 Local 分支、`match_*`、`ensure_embedding_service`；此步必须先于 KB 工具与引用工具。
5. **实现 MCP stdio 协议与工具层**：依赖 3/4 的实现；先保证 stdout 纯净、stderr 日志、EOF 退出、错误/空结果/截断语义，再接入具体查询；工具层只做只读调用。
6. **DSH 侧只读 profile 接线与离线验证**：在独立 profile/`--patch` 中插入 `@deepseek-ai/dsh-mcp-client`（stdio: `baton mcp-readonly ...`），用 `dsh --profile <name> --dump-config` 验证组合，再在 headless 中确认 `mcp__baton__*` 工具出现（实施阶段；本轮未执行）。
7. **全量回归**：运行 `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`cargo run -- --demo`、`cargo run -- --acceptance`（按项目 AGENTS.md 要求）；确认无新增依赖冲突、旧库迁移、HTTP/WebUI 不变；记录真实联调结果与未验证项。
8. **只有在上述全部通过后**，才考虑增加写回/执行能力或替换工作流（需另行设计，不属于本次只读移植）。

---

## 15. 仍需人工决定的问题

1. **状态权威归属**：DSH Session 是否只负责新对话/推导，Baton SQLite 是否仍是题目状态唯一权威？是否接受 DSH 对话与实际执行状态不双向同步（即只读查看旧 Baton 数据，不回写）？若要回写，由谁提交事务、如何处理 stale/幂等/暂停/停止？
2. **主 Agent 边界**：DSH 是否只接管新会话的通用工具循环，还是也要替换 Baton 的 Workflow/Executor/Observer？若替换，是否接受丢失 M1/M2/EC 现有语义并重写验收？
3. **只读工具范围**：是否只暴露 KB 状态/发布元数据/文档元数据/历史引用/脱敏历史摘要（§8.1 建议），还是允许暴露对话/搜索/模型 Probe/指纹匹配（会引入网络、费用与外发风险；`local_model` 还有未检查 `kb_share_allowed` 的源码风险）？
4. **授权模型**：`resolve_reference` 的 `authorized` 由谁决定？本地单用户场景是否默认 `true`（当前 HTTP 行为），还是只读 MCP 默认 `false`/仅返回聚合？是否需要为不同 DSH Session/profile 隔离可访问的 `data_dir`/KB 根？
5. **KB 策略可信度**：外部宿主读取 `policy.json`/归档发布包时，是否需验证策略签名/版本单调/允许目录边界（当前源码未强制）？`policy.json` 缺失时 `find_policy` 回退空撤回（`release.rs:309-313`），在只读服务中是否应按 fail-closed error 处理？
6. **`local_model` 外发**：是否禁用该模式用于只读服务；若未来暴露匹配，是否要求 loopback/显式 `kb_share_allowed` 与审计？（当前源码未检查 `local_model` 外发许可，见 §9。）
7. **凭据所有权**：DSH `.credentials.yaml` 与 Baton `config.toml`/`model_profiles.toml`/`tools.toml`/`ssh_hosts.toml` 两套凭据是否继续并存？只读 MCP 是否明确禁止读取任何凭据文件？若未来需要让 DSH 调用 Baton 模型/工具，凭据由哪侧持有、如何避免写入 DSH 日志？
8. **进程与并发**：只读 MCP 是否与运行中的 Baton 主服务共享同一 `data_dir`（只读 SQLite 并发的 WAL 行为需实测），还是读取离线备份/只读副本？若共享，是否需要明确 SQLite busy/retry/“Baton 已运行时只读”的语义？
9. **日志与会话内容边界**：DSH 会话默认保留工具输入/输出原文（`dsh-mcp-client` 成功结果保留原始内容，`README.zh.md:118`；telemetry 无监听器原样导出，`D/docs/subsystems/session-telemetry.zh.md:142-144`）；是否接受只读 MCP 返回的摘要进入 DSH 会话/遥测，是否需要额外脱敏插件/关闭遥测？
10. **接口/部署形态**：只读入口放在现有 `baton` 二进制子命令，还是独立 bin/独立 crate？是否允许新增依赖（如 MCP SDK）？是否需要在仓库中提供 DSH profile patch 示例（不改用户 `~/.dsh`），还是仅文档说明？
11. **旧模块保留策略**：README 标注的“工具层/指纹匹配层需修复”（`README.md:106-107`）是否在移植前修复，还是只读服务只封装其稳定子集（KB 发布包/引用）并隔离已知未完善部分？
12. **验收与文档更新**：若改变架构，`AGENTS.md` 的 M1/M2/V1 验收要求是否修订？本次只读移植是否要求新增专门的 MCP 兼容性验收用例（建议是，但不修改既有验收文件）。

---

## 附录 A：本轮未执行的操作与限制

- 未修改任何业务源码、配置、数据库、测试或 `~/.dsh` 文件；唯一改动为新增本报告 `Baton-Lite-Portability-Audit.md`。
- 未运行 `cargo build`/`cargo fmt`/`cargo clippy`/`cargo test`/`cargo run -- --demo`/`--acceptance`；所有测试结论来自现有测试源码与 `docs/ACCEPTANCE.md` 记录，不代表本轮实测通过。
- 未启动 Baton/DSH 服务（只运行过 `dsh --profile headless --dump-config` 只读配置导出与 `dsh --version`）；未进行任何真实网络请求/远程执行/赛题运行。
- 未读取 `~/.dsh/.credentials.yaml`、Baton `~/.config/baton/*.toml` 或实际环境变量值；本报告不包含任何真实密钥、Token、密码、SSH 凭据或敏感配置值。
- 未核对 GitHub 官方仓库最新代码；DSH 结论以本机安装包 `0.3.0-rc.4` 的 `docs/`、`src/`、各包 `README*.md` 与 `node_modules` 为准。
- 本地 `~/.dsh/profiles/headless/cordis.patch.yml` 仅确认结构与插件启用状态（provider 配置、`credentials: disabled false`），未复述其配置值中的任何敏感信息；未验证 DSH 实际启动/MCP 连接。

## 附录 B：关键源码索引（按主题）

- **启动与状态机**：`src/main.rs:96-149`、`src/engine/mod.rs:42-77,264-396,400-463,593-688,869-1389`、`src/engine/actions.rs:805-1286,1405-1508,1561-2730,2788-3197`、`src/engine/rounds.rs:174-416,439-732,1514-1728,1731-2266`。
- **存储/迁移/只读**：`src/store.rs:22-421,589,608-774,3793-4014,4022-4789,4794-5473,5536-5833,5840-6489,7553+`。
- **隔离/快照/日志**：`src/executor/mod.rs:125-251,255-820`、`src/executor/tasks.rs:42-198,560-1080`、`src/executor/prepare.rs:45-287`、`src/executor/shell.rs:252-398`、`src/executor/log.rs:13-74`、`src/snapshots/mod.rs:330-1352`。
- **工具/SSH/MCP**：`src/tools/mod.rs:53-63,248-390,437-527,569-694,935-989,1605-1805,2060-2267`、`src/tools/store.rs:127-308,730-897`、`src/tools/ssh.rs:14-301`、`src/tools/mcp.rs:33-235,388-504,630-680`、`src/tools_api.rs:10,194-476,515-531,774-867,938-941,1190-1295,1756-2020`。
- **KB V2/指纹/隐私**：`src/fingerprint/mod.rs:25-27,49-222,238-601`、`src/fingerprint/release.rs:19-52,183-415,495-805`、`src/fingerprint/local.rs:44-210,596-642`、`src/fingerprint/local_model.rs:111-220,400-430`、`src/fingerprint/embedding.rs:489-520`、`src/fingerprint/fusion.rs:34-75`、`src/privacy.rs:15-110`、`scripts/knowledge/release_tool.py:54,147,192,364,371,443`。
- **对话/搜索/Probe/LLM/配置**：`src/dialogue/mod.rs:1-33,209-427,432-616`、`src/search/mod.rs:100-362,364-560,702-743`、`src/probe/mod.rs:1-60,711-870,1296-1399`、`src/probe/model.rs:144-270,272-477`、`src/llm/mod.rs:24-151,600-918,993-1146,1199-1525,1538-1934`、`src/llm/openai.rs:377-435,604-640,671-709,764-798`、`src/config.rs:45-106,108-195,219-377,379-486,499-560,751-824,1916-2066,2313-2485`、`src/config_api.rs:33-63,188-335,1034-1075,1439-1544,1550-1797,1881-2038`、`src/config_profiles.rs:1-7,59-69,579-711,822-1043`。
- **HTTP/Web/测试**：`src/http.rs:33-208,273-322,408-435,760-1016`、`web/app.js:27,200-201,855-898`、`src/demo.rs:29-63,138-482`、`tests/common/mod.rs:1-265,1038-1143`、`tests/kb_v2_acceptance.rs:136-500`、`src/fingerprint/tests.rs:3266-3417`。
- **DSH 本机文档**：`D/package.json:4`、`D/README.zh.md:5-39`、`D/docs/cordis-primer.zh.md:9-13`、`D/docs/cookbook/adding-a-tool.zh.md:9-62`、`D/docs/architecture.zh.md:1-25,134-160`、`D/docs/user/develop/basic/publish.zh.md:120-134`、`N/dsh-mcp-client/README.zh.md:12,30-125,173-187`、`N/dsh-headless/README.zh.md:12,28-106,183-192`、`N/dsh-base/cordis.patch.yml:90-94,142-145,175-180,258-295,328-335,373-376,456-465,535-536,563-576`、`N/dsh-session-persistence-jsonl/README.zh.md:12,36-50`、`N/dsh-session-persistence-sqlite/README.zh.md:12,32-105`、`N/dsh-credentials-local/README.zh.md:12,42-115`、`N/dsh-llm-pi-ai/README.zh.md:12,28-97`、`N/dsh-compaction-basic/README.zh.md:12,28-86`、`N/dsh-token-meter/README.zh.md:12,36-68`、`N/dsh-skill-filesystem/README.zh.md:12,34-56,148`、`N/dsh-fs-local/README.zh.md`、`N/dsh-fs-sandbox/README.zh.md`、`N/dsh-permission-presets/README.zh.md`、`D/docs/subsystems/{approval,sandbox,permission-presets,tools,settings,session-telemetry,workspace}.zh.md`。

（完）





