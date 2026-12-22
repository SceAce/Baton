# Baton Current State Audit

> 审查对象：`/Users/scemac/My_github/Baton` 当前工作区（含未提交修改与未跟踪文件）。
> 审查方式：只读源码审查；未修改任何代码、数据库或配置，未执行会写入数据的命令，未运行测试。
> 审查日期：2026-12-22。
> 说明：本文所有“已实现 / 部分实现 / 仅定义未使用 / 文档存在但代码未实现 / 尚未实现 / 无法确认”判断均以当前源码读写逻辑为准，不以字段名或文档描述代替代码事实。

---

## 0. 结论摘要

1. **当前不存在名为 “Baton State” 的统一版本化数据结构。** 现有实现是“`problems` 行 + 多张业务表 + `problems.state_json` 兼容摘要 + `knowledge_items/knowledge_evidence` 规范化知识表”的组合；没有 `state_version`、`schema_version` 或 `project_revision` 字段。
2. **V2 设计稿中的五张表 `project_revisions`、`knowledge_revisions`、`state_changes`、`open_issues`、`task_rationales` 在源码与仓库文档中均不存在。** 设计稿本身也不在仓库内，无法逐条核对设计稿条款。
3. **知识领域已部分实现 Plan Schema v2**：`knowledge_items`、`knowledge_evidence`、`state_updates`（add/retract/supersede）、`read_evidence` 工具均已落地。但缺少独立版本、验证记录、操作者、修改原因、材料版本维度、迁移事务性，且旧版 `state_json` 与新版知识表之间存在双权威/混合路径问题。
4. **状态维护没有统一入口**：`problems` 的 `status`、`waiting_json`、`control_version`、`input_revision` 等字段由 `engine/actions.rs`、`engine/mod.rs`、`engine/rounds.rs`、`store.rs` 多处直接 SQL 更新；仅 `transition_to_waiting`、`transition_stopping_to_stopped` 两个转换有辅助函数。
5. **历史审计不完整**：无操作者字段；知识状态变化不写事件；目标/控制/预算修改不保存修改前值；`events` 可被 `event_retention` 裁剪；`problem_restarts` 表已定义但未使用；`fingerprints.query_json` 始终写入 `null`。
6. **事务一致性总体较好**：SQLite 单连接 + `Mutex<Connection>` + `with_tx` 事务 + 提交后通知；多数状态变更与事件在同一事务提交。但存在多事务串联流程（创建题目/上传材料/初始指纹/恢复快照）和启动回填不在事务内的问题。
7. **权限模型是“本机单用户信任模型”**：HTTP API 无认证、无 Host/Origin 校验；任何能访问监听地址的调用者都等价于 Human/API 角色；数据库文件本身无角色隔离。

---

## 1. 项目现状摘要

### 1.1 版本、Git 与工作区

| 项目 | 值 | 证据 |
| --- | --- | --- |
| Cargo 包版本 | `0.1.0` | `Cargo.toml` `[package] version = "0.1.0"` |
| API 版本常量 | `v1` | `src/types.rs:9` `pub const API_VERSION: &str = "v1";` |
| 当前分支 | `master` | `git branch --show-current` |
| 当前 commit | `1d94924de142e262771cc3896c1f0c340289540a` | `git rev-parse HEAD` |
| 未提交修改 | 有：42 个已跟踪文件修改 + 6 个未跟踪文件/目录 | `git status --short` |
| 未跟踪文件 | `scripts/state_ab.py`、`src/embedding_service.rs`、`src/fingerprint/fusion.rs`、`src/probe/model.rs`、`tests/probe_tools.rs`、`tests/state_passing.rs` | `git status --short` |
| 最近提交 | `1d94924 fact:README.md` 等 5 条 README 提交 | `git log --oneline -5` |

未提交修改中包含本次审查重点相关的实现：`src/store.rs`（+727 行，新增 `report_digests`、`knowledge_items`、`knowledge_evidence` 及回填/去重逻辑）、`src/engine/rounds.rs`（+223 行，Plan Schema v2 提交逻辑）、`src/workflow/validate.rs`（+304 行，`state_updates` 校验）、`src/executor/tasks.rs`（+1360 行，`read_evidence` 等）、`src/types.rs`（+119 行，知识/证据类型）、`docs/ACCEPTANCE.md`（+284 行，第 22–28 节记录）。

### 1.2 主要技术栈与持久化方式

| 层次 | 技术 | 证据 |
| --- | --- | --- |
| 语言/构建 | Rust 2021，Cargo | `Cargo.toml` |
| 异步运行时 | Tokio（`features = ["full"]`） | `Cargo.toml` |
| HTTP/SSE | Axum 0.8.9 | `Cargo.toml`；`src/http.rs:61-179` |
| 数据库 | SQLite（`rusqlite 0.44`，`bundled`） | `Cargo.toml`；`src/store.rs:953-973` |
| 序列化 | serde / serde_json / toml | `Cargo.toml` |
| 文件存储 | 内容寻址 blob、attempt 工作区、快照目录 | `src/store.rs:2415-2417`；`src/executor/prepare.rs`；`src/snapshots/mod.rs` |
| 配置 | TOML 文件（主配置、工具、SSH、模型方案） | `src/config.rs:2453-2455`；`src/tools/store.rs:299-307`；`src/config_profiles.rs:57-60` |
| 前端 | 原生 HTML/CSS/JS | `web/index.html`、`web/app.js`、`web/style.css` |

SQLite 打开参数：`journal_mode=WAL`、`synchronous=NORMAL`、`foreign_keys=ON`、`busy_timeout=5s`（`src/store.rs:957-960`）。数据库文件固定为 `<data_dir>/baton.db`（`src/store.rs:955`）。数据目录通过 `.baton.lock` 的 `flock` 独占（`src/engine/mod.rs:42-77`），同一数据目录只允许一个 Baton 进程。

### 1.3 与状态管理相关的模块及职责

| 模块 | 路径 | 状态管理职责 |
| --- | --- | --- |
| Store | `src/store.rs` | 唯一 SQLite 连接与事务入口；建表/迁移/回填；所有表的读写；事件追加与裁剪；启动恢复；状态视图组装 |
| Engine | `src/engine/mod.rs` | `AppState` 组装；协调器循环；等待/停止转换；预算限制；上下文摘要；启动恢复 |
| Engine Actions | `src/engine/actions.rs` | 创建题目、上传材料、消息、目标更新、控制动作、候选决策、任务重试、快照恢复；材料效果应用 |
| Engine Rounds | `src/engine/rounds.rs` | 决策轮次捕获、上下文构建、计划校验、提交事务（状态/任务/知识/结论/事件/用量）、失败处理 |
| Workflow | `src/workflow/{mod,llm,mock,validate}.rs` | 计划生成与校验；`PlanOutput` / `state_updates` 解析；系统提示；上下文压缩 |
| Executor | `src/executor/{mod,prepare,tasks,shell,inspect,log}.rs` | 独立工作区执行；报告与快照生成；`read_evidence` 只读证据工具 |
| Observer | `src/observer/{mod,detect}.rs` | 独立扫描报告/日志；候选检测与入库；候选事件重放保护 |
| Probe | `src/probe/{mod,model,parsers}.rs` | 材料属性探测；可选模型 Probe 分析（只读参考） |
| Fingerprint | `src/fingerprint/{mod,local,embedding,local_model,fusion}.rs` | 本地知识库/向量/混合检索；候选指纹写入 |
| Search / Dialogue | `src/search/mod.rs`、`src/dialogue/mod.rs` | 外部检索/对话建议；结果通过任务报告进入状态 |
| Snapshots | `src/snapshots/mod.rs` | 快照清单写入、校验、恢复、启动对账 |
| Tools | `src/tools/{mod,store,mcp,ssh}.rs` | 工具注册/路由/配置；工具配置存 TOML，不在 SQLite |
| Config | `src/config.rs`、`src/config_api.rs`、`src/config_profiles.rs` | 配置加载/热更新/持久化；模型方案文件 |
| HTTP | `src/http.rs` | 路由、SSE、静态资源、安全响应头；无认证层 |
| Types | `src/types.rs` | 领域类型、API 视图、计划/知识/证据结构 |

### 1.4 数据库初始化、Schema 管理与迁移机制

- **建表**：`SCHEMA` 常量包含全部 `CREATE TABLE IF NOT EXISTS` 与索引（`src/store.rs:19-310`）；`Store::open` 执行 `conn.execute_batch(SCHEMA)`（`src/store.rs:961`）。
- **列迁移**：`migrate_problem_columns` 用 `PRAGMA table_info(problems)` 检查并仅对 `problems.model_retry_count` 执行 `ALTER TABLE ... ADD COLUMN`（`src/store.rs:448-465`）。没有其他表的列迁移逻辑。
- **数据回填**：
  - `backfill_knowledge_items`：对 `knowledge_items` 计数为 0 的题目，从 `problems.state_json` 插入 `fact/assumption/excluded` active 条目（`src/store.rs:903-950`）。
  - `backfill_report_digests`：对没有 `report_digests` 的报告，从 `reports` 重建 digest（`src/store.rs:807-901`）。
- **版本管理**：没有 `schema_version` / `user_version` / `migrations` 表；没有迁移版本号；没有迁移失败回滚或备份机制。迁移/回填在 `Store::open` 中直接执行，未包在显式事务内（`src/store.rs:961-964`）。
- **幂等性**：`CREATE TABLE IF NOT EXISTS` 幂等；`migrate_problem_columns` 按列存在性幂等；`backfill_report_digests` 用 `NOT EXISTS` + `INSERT OR REPLACE` 幂等；`backfill_knowledge_items` 以“该题目 `knowledge_items` 数量 > 0 则跳过”实现幂等，但**不是崩溃原子**（见 §8.3）。
- **文档记录**：`docs/ACCEPTANCE.md:747` 声称“`Store::open` 自动建表，并对旧库按 `state_json` 回填 active 条目（幂等）”；代码实现与文档一致，但“幂等”仅指重复启动不重复插入，不覆盖部分失败场景。

### 1.5 是否存在 Baton State 的版本定义

- **不存在** `baton_state_version`、`state_version`、`schema_version` 或 `project_revision` 字段/表。
- 仅有 `API_VERSION = "v1"`（`src/types.rs:9`）和注释/文档中的 “Plan Schema v2”（`src/types.rs:1022`、`src/types.rs:1062`、`docs/ACCEPTANCE.md:742-754`）。Plan Schema v2 指 `PlanOutput.state_updates` 的可选结构，不是持久化状态的版本号。
- 快照文件有独立的 `format_version`（`src/types.rs:1996`，`src/snapshots/mod.rs:803-808`），仅约束快照清单格式，与 Baton State 无关。

### 1.6 内存状态与持久化状态

| 状态 | 存放位置 | 是否持久化 | 证据 |
| --- | --- | --- | --- |
| 题目/控制/等待/预算/用量/兼容 state_json | `problems` 表 | 是 | `src/store.rs:22-50` |
| 附件元数据与探测结果 | `materials` 表 | 是 | `src/store.rs:52-69` |
| 附件原始内容 | `<data_dir>/blobs/<sha256>` 文件 | 是 | `src/store.rs:2415-2417`；`src/engine/actions.rs:217-331` |
| 任务/尝试/报告/摘要 | `tasks`、`task_attempts`、`reports`、`report_digests` | 是 | `src/store.rs:94-167` |
| 消息/结论/决策轮次 | `messages`、`conclusions`、`decision_runs` | 是 | `src/store.rs:169-246` |
| 规范化知识/证据引用 | `knowledge_items`、`knowledge_evidence` | 是 | `src/store.rs:200-224` |
| 候选/候选事件 | `candidates`、`candidate_events` | 是 | `src/store.rs:248-271` |
| 快照索引/清单/文件 | `snapshots` 表 + `problems/<pid>/snapshots/<sid>/` | 是 | `src/store.rs:273-286`；`src/snapshots/mod.rs:330-415` |
| 事件流 | `events` 表 | 是（可裁剪） | `src/store.rs:288-296`、`1048-1060` |
| 幂等请求 | `idempotency_requests`、`material_uploads`、`messages.request_id`、`problems.request_id` | 是 | `src/store.rs:298-304`、`71-76`、`24`、`172` |
| 题目重启记录 | `problem_restarts` 表 | 表存在，代码未使用 | `src/store.rs:306-309`（全仓无读写调用） |
| 活跃决策轮次 ID | `Runtime.active_rounds`（`StdMutex<HashMap<...>>`） | 否 | `src/engine/mod.rs:81`、`115-144` |
| 正在执行的 attempt 取消令牌 | `Runtime.attempt_cancels` | 否 | `src/engine/mod.rs:83`、`153-177` |
| 初始化中的题目集合 | `Runtime.initializing` | 否 | `src/engine/mod.rs:82`、`146-151` |
| 报告批处理等待时间 | `Runtime.batch_waiters` | 否 | `src/engine/mod.rs:84-90`、`179-224` |
| 配置热更新快照 | `ConfigRuntime`（`Arc<RwLock<...>>`） | 配置本身持久化在 TOML | `src/config.rs`；`src/config_api.rs:1476-1530` |
| 工具/MCP 发现缓存 | `ToolManager` 内存 | 否（配置在 `tools.toml`） | `src/tools/mod.rs`；`src/tools/store.rs:299-307` |
| 嵌入服务子进程句柄 | `AppState.managed_embedding` | 否 | `src/engine/mod.rs:347`；`src/embedding_service.rs` |
| 事件广播通道 | `Store.event_tx`（`broadcast::Sender`） | 否 | `src/store.rs:390`、`965` |

### 1.7 数据管理模块关系图

```mermaid
flowchart TB
    UI[WebUI / HTTP API / SSE] --> HTTP[src/http.rs 路由与响应头]
    HTTP --> ACTIONS[engine/actions.rs<br/>控制/消息/目标/上传/恢复/候选]
    HTTP --> STORE[src/store.rs<br/>SQLite 单连接 + with_tx]
    HTTP --> CONFIG[config_api.rs / config_profiles.rs<br/>TOML 配置与方案]
    HTTP --> TOOLSAPI[tools_api.rs<br/>tools.toml / ssh_hosts.toml]

    COORD[engine/mod.rs 协调器] --> STORE
    COORD --> ROUNDS[engine/rounds.rs<br/>决策轮次/提交]
    ROUNDS --> WORKFLOW[workflow/*<br/>PlanOutput / state_updates]
    ROUNDS --> STORE
    ROUNDS --> EXECUTOR[executor/*<br/>独立工作区执行]

    EXECUTOR --> STORE
    EXECUTOR --> FILES[(blobs / attempts / snapshots 文件)]
    EXECUTOR --> SNAP[snapshots/mod.rs<br/>清单写入/校验/恢复]
    SNAP --> FILES

    OBS[observer/*<br/>候选检测] --> STORE
    OBS --> FILES

    PROBE[probe/*] --> ACTIONS
    FP[fingerprint/*] --> ACTIONS
    SEARCH[search/*] --> EXECUTOR
    DIALOGUE[dialogue/*] --> EXECUTOR

    STORE --> DB[(baton.db SQLite<br/>problems/materials/tasks/reports/<br/>messages/conclusions/knowledge_items/<br/>knowledge_evidence/decision_runs/<br/>candidates/snapshots/events/...)]
    STORE --> EVENTS[events 广播] --> COORD
    STORE --> EVENTS --> OBS
    STORE --> EVENTS --> HTTP
```

**关键事实**：`Store` 是唯一持有 SQLite 连接的对象（`src/store.rs:388-394`），所有写操作通过 `Store::with_tx`（`src/store.rs:992-1009`）或 `Store::open` 内的直接连接执行。`Engine` 的 `actions`/`rounds`/`mod` 以及 `store.rs` 的恢复/收尾函数都直接写 SQL，没有独立的 Repository/DAO 层。

---

## 2. 数据库完整结构审查

### 2.1 表清单总览

当前 `SCHEMA` 定义 19 张表（`src/store.rs:19-310`）：

| # | 表名 | 类别 | 是否存在 | 说明 |
| --- | --- | --- | --- | --- |
| 1 | `problems` | 权威主表 | 是 | 题目定义、控制状态、等待原因、预算、用量、兼容 `state_json` |
| 2 | `materials` | 权威元数据 | 是 | 附件版本、哈希、探测结果、分享策略 |
| 3 | `material_uploads` | 幂等台账 | 是 | 上传请求 ID 与 payload 哈希 |
| 4 | `fingerprints` | 派生 | 是 | 初始/报告指纹匹配结果 |
| 5 | `tasks` | 权威执行记录 | 是 | 任务定义、去重键、状态、尝试计数 |
| 6 | `task_attempts` | 权威执行记录 | 是 | 每次尝试的工作区/日志/快照/报告/材料版本 |
| 7 | `reports` | 权威报告 | 是 | 尝试结果、已知/未知/卡点/候选、处理标记 |
| 8 | `report_digests` | 派生缓存 | 是 | 报告的结构化摘要 |
| 9 | `messages` | 权威人类输入 | 是 | 追问/目标更新消息、幂等、处理轮次 |
| 10 | `conclusions` | 权威历史输出 | 是 | 每轮结论、事实快照、证据、复用关系 |
| 11 | `knowledge_items` | 权威规范化知识 | 是 | 知识条目与生命周期状态 |
| 12 | `knowledge_evidence` | 权威证据引用 | 是 | 知识条目到来源的引用 |
| 13 | `decision_runs` | 权威审计 | 是 | 每轮决策状态、输入快照、计划、用量 |
| 14 | `candidates` | 权威候选/人工判断 | 是 | 候选值、状态、来源、材料版本 |
| 15 | `candidate_events` | 幂等台账 | 是 | 候选检测事件去重 |
| 16 | `snapshots` | 权威索引 | 是 | 快照索引（文件在磁盘） |
| 17 | `events` | 审计/通知日志 | 是 | 按题目递增序号的事件流（可裁剪） |
| 18 | `idempotency_requests` | 幂等台账 | 是 | 控制/重试/恢复/候选决策请求去重 |
| 19 | `problem_restarts` | 未使用 | 是（仅定义） | 无任何读写调用 |

**重点检查的 V2 表存在性**：

| V2 设计表 | 是否存在 | 对应/替代 | 证据 |
| --- | --- | --- | --- |
| `problems` | 是 | 同名 | `src/store.rs:22-50` |
| `materials` | 是 | 同名 | `src/store.rs:52-69` |
| `blobs` | **否** | 无表；原始内容存 `<data_dir>/blobs/<sha256>` 文件 | `src/store.rs:2415-2417` |
| `knowledge_items` | 是 | 同名 | `src/store.rs:200-214` |
| `knowledge_evidence` | 是 | 同名 | `src/store.rs:216-224` |
| `events` | 是 | 同名 | `src/store.rs:288-296` |
| `messages` | 是 | 同名 | `src/store.rs:169-183` |
| `conclusions` | 是 | 同名 | `src/store.rs:185-198` |
| `reports` | 是 | 同名 | `src/store.rs:137-158` |
| `report_digests` | 是 | 同名 | `src/store.rs:160-167` |
| `snapshots` | 是 | 同名 | `src/store.rs:273-286` |
| `candidates` | 是 | 同名 | `src/store.rs:248-263` |
| `project_revisions` | **否** | 无；仅 `problems.target_revision` + `messages(kind=target_update)` + `events(target_updated)` | 全仓无匹配 |
| `knowledge_revisions` | **否** | 无；仅 `knowledge_items.supersedes` 单指针 | 全仓无匹配 |
| `state_changes` | **否** | 无；状态变化散落在 `events` 与各业务表 | 全仓无匹配 |
| `open_issues` | **否** | 无；等待原因在 `problems.waiting_json`，卡点在 `reports.blockers_json`，缺材料由 `build_missing_groups` 实时派生 | 全仓无匹配 |
| `task_rationales` | **否** | 无；任务理由仅在 `decision_runs.plan_json` / `conclusions` 中间接可见 | 全仓无匹配 |

### 2.2 每张表的详细说明

#### 2.2.1 `problems`

- **业务含义**：题目主记录；保存工程定义、生命周期状态、控制版本、等待原因、预算/用量、兼容知识摘要。
- **主要字段及类型**（`src/store.rs:22-50`）：
  - `id TEXT PRIMARY KEY`
  - `request_id TEXT UNIQUE`、`request_hash TEXT`
  - `title TEXT NOT NULL`、`target TEXT NOT NULL`
  - `target_revision INTEGER NOT NULL DEFAULT 1`
  - `status TEXT NOT NULL`
  - `control_version INTEGER NOT NULL DEFAULT 1`、`control_epoch INTEGER NOT NULL DEFAULT 0`
  - `waiting_json TEXT`、`outcome TEXT`、`completion_json TEXT`
  - `private_markers_json TEXT NOT NULL DEFAULT '[]'`
  - `budget_json TEXT NOT NULL DEFAULT '{}'`、`usage_json TEXT NOT NULL DEFAULT '{}'`
  - `cost_spent_usd REAL NOT NULL DEFAULT 0`、`workflow_calls INTEGER NOT NULL DEFAULT 0`、`external_calls INTEGER NOT NULL DEFAULT 0`
  - `state_json TEXT NOT NULL DEFAULT '{"facts":[],"assumptions":[],"excluded":[]}'`
  - `input_revision INTEGER NOT NULL DEFAULT 1`、`decided_revision INTEGER NOT NULL DEFAULT 0`
  - `retry_granted INTEGER NOT NULL DEFAULT 0`、`model_retry_count INTEGER NOT NULL DEFAULT 0`
  - `created_at TEXT NOT NULL`、`updated_at TEXT NOT NULL`
  - `last_event_seq INTEGER NOT NULL DEFAULT 0`、`min_event_seq INTEGER NOT NULL DEFAULT 1`
- **主键**：`id`。
- **外键**：无。
- **唯一性约束**：`request_id UNIQUE`。
- **版本字段**：`target_revision`、`control_version`、`control_epoch`、`input_revision`、`decided_revision`；无 `project_revision`。
- **时间字段**：`created_at`、`updated_at`。
- **数据来源**：`create_problem` 插入（`src/store.rs:1198-1312`）；后续由 `engine/actions.rs`、`engine/mod.rs`、`engine/rounds.rs`、`store.rs` 恢复/收尾更新。
- **允许的修改方式**：直接 SQL `UPDATE`（无统一函数）；通过 `with_tx` 事务。`title` 无更新路径；`target` 仅 `update_target`；`status`/`waiting_json`/`control_version` 等由控制/协调/轮次/恢复路径更新。
- **删除及保留策略**：无删除 API；`ON DELETE` 无父表；子表引用它时 `ON DELETE CASCADE`。无自动清理。
- **权威/派生**：整行对控制/工程/用量是权威；`state_json` 是兼容/派生摘要（但旧版路径会把它当输入，见 §4）。
- **证据**：`src/store.rs:22-50`、`1198-1312`、`2922-2980`；`src/engine/actions.rs:805-922`、`1704-1806`、`1808-2162`；`src/engine/rounds.rs:1784-2320`。

#### 2.2.2 `materials`

- **业务含义**：题目附件版本元数据；同一文件名可多次上传形成 `version_no`。
- **主要字段及类型**（`src/store.rs:52-69`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`upload_request_id TEXT`、`version_no INTEGER NOT NULL`、`filename TEXT NOT NULL`、`sha256 TEXT NOT NULL`、`size INTEGER NOT NULL`、`kind TEXT NOT NULL`、`mime TEXT NOT NULL`、`encoding TEXT`、`share_allowed INTEGER NOT NULL DEFAULT 0`、`probe_json TEXT NOT NULL`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`。
- **唯一性约束**：`UNIQUE(problem_id, filename, sha256)`、`UNIQUE(problem_id, filename, version_no)`。
- **版本字段**：`version_no`（按 `problem_id + filename` 递增，`MAX(version_no)+1`，`src/store.rs:1256-1260`、`1375-1379`）。
- **时间字段**：`created_at`。
- **数据来源**：创建题目时随 `create_problem` 插入；后续 `add_materials` 插入。
- **允许的修改方式**：仅 `share_allowed` 可在重复上传相同 `(problem_id, filename, sha256)` 时由 0 升级为 1（`src/store.rs:1363-1369`）；其他字段无更新路径。
- **删除及保留策略**：无删除 API；随题目级联删除（但 blob 文件不清理）。
- **权威/派生**：元数据权威；`probe_json` 是上传时计算的派生探测结果，之后不重算。
- **证据**：`src/store.rs:52-69`、`1255-1279`、`1355-1400`；`src/engine/actions.rs:924-972`。

#### 2.2.3 `material_uploads`

- **业务含义**：上传请求幂等台账。
- **字段**：`request_id TEXT PK`、`problem_id TEXT NOT NULL`、`payload_hash TEXT NOT NULL`、`created_at TEXT NOT NULL`（`src/store.rs:71-76`）。
- **主键**：`request_id`。
- **外键**：无。
- **唯一性约束**：主键。
- **版本/时间**：无版本；`created_at`。
- **数据来源/修改**：`add_materials` 插入（`src/store.rs:1402-1405`）；无更新/删除。
- **权威/派生**：幂等台账，权威。
- **证据**：`src/store.rs:71-76`、`1327-1342`、`1402-1405`。

#### 2.2.4 `fingerprints`

- **业务含义**：材料/报告指纹匹配结果（初始、任务、报告）。
- **字段**（`src/store.rs:78-92`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`material_id TEXT`、`kind TEXT NOT NULL`、`task_id TEXT`、`attempt_id TEXT`、`status TEXT NOT NULL`、`backend TEXT NOT NULL`、`candidates_json TEXT NOT NULL DEFAULT '[]'`、`error TEXT`、`query_json TEXT`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`material_id`/`task_id`/`attempt_id` 无外键。
- **唯一性约束**：无；报告指纹去重由应用层 `add_report_fingerprint_if_absent` 按 `(problem_id, kind='report', attempt_id)` 查询实现（`src/store.rs:1451-1483`）。
- **版本字段**：无；`query_json` 始终写入 `Value::Null.to_string()`（`src/store.rs:1440`、`1476`），**仅定义未使用**。
- **时间字段**：`created_at`。
- **数据来源**：`ensure_initial_fingerprints`（`src/engine/actions.rs:622-802`）、任务执行（`src/executor/tasks.rs`）、报告指纹回填（`src/engine/rounds.rs:173-437`）。
- **允许的修改方式**：仅插入；无更新/删除。
- **权威/派生**：派生数据；来源为材料/报告 + 本地知识库/模型。
- **证据**：`src/store.rs:78-92`、`1423-1483`；`src/engine/actions.rs:622-802`。

#### 2.2.5 `tasks`

- **业务含义**：Workflow 派发的任务台账；同一题目内按 `dedupe_key` 去重。
- **字段**（`src/store.rs:94-113`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`dedupe_key TEXT NOT NULL`、`kind TEXT NOT NULL`、`title TEXT NOT NULL`、`input_json TEXT NOT NULL DEFAULT '{}'`、`requirements_json TEXT NOT NULL DEFAULT '[]'`、`status TEXT NOT NULL`、`current_attempt_id TEXT`、`attempt_count INTEGER NOT NULL DEFAULT 0`、`created_run_id TEXT`、`created_round INTEGER NOT NULL DEFAULT 0`、`suppressed_count INTEGER NOT NULL DEFAULT 0`、`last_suppressed_at TEXT`、`created_at TEXT NOT NULL`、`updated_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`current_attempt_id` 无外键。
- **唯一性约束**：`UNIQUE(problem_id, dedupe_key)`。
- **版本字段**：无；`attempt_count` 是计数不是版本。
- **时间字段**：`created_at`、`updated_at`、`last_suppressed_at`。
- **数据来源**：`commit_round_tx` 新建/重试/抑制（`src/engine/rounds.rs:1903-2062`）；`retry_task`（`src/engine/actions.rs:2315-2466`）；`apply_material_effects` 重新入队（`src/engine/actions.rs:1070-1151`）；`restore_snapshot` 更新当前尝试（`src/engine/actions.rs:2620-2623`）。
- **允许的修改方式**：状态、当前尝试、计数、抑制计数、更新时间；无删除。
- **权威/派生**：权威执行台账。
- **证据**：`src/store.rs:94-113`；`src/engine/rounds.rs:1903-2062`。

#### 2.2.6 `task_attempts`

- **业务含义**：任务每次尝试的执行记录。
- **字段**（`src/store.rs:115-135`）：`id TEXT PK`、`task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE`、`problem_id TEXT NOT NULL`、`attempt_no INTEGER NOT NULL`、`status TEXT NOT NULL`、`workspace_path TEXT NOT NULL`、`log_path TEXT NOT NULL`、`snapshot_id TEXT`、`report_id TEXT`、`restored_from_snapshot_id TEXT`、`material_versions_json TEXT NOT NULL DEFAULT '[]'`、`cancel_requested INTEGER NOT NULL DEFAULT 0`、`error TEXT`、`created_at TEXT NOT NULL`、`started_at TEXT`、`finished_at TEXT`。
- **主键**：`id`。
- **外键**：`task_id -> tasks(id) ON DELETE CASCADE`；`problem_id` 无外键；`snapshot_id`/`report_id` 无外键。
- **唯一性约束**：`UNIQUE(task_id, attempt_no)`。
- **版本字段**：`attempt_no`。
- **时间字段**：`created_at`、`started_at`、`finished_at`。
- **数据来源**：`commit_round_tx`、`retry_task`、`apply_material_effects`、`restore_snapshot`、`claim_next_attempt_excluding`、`finalize_attempt_tx`、启动恢复。
- **允许的修改方式**：状态、错误、时间、报告/快照引用、材料版本、取消标记；无删除。
- **权威/派生**：权威执行记录。
- **证据**：`src/store.rs:115-135`、`2437-2589`、`3948-4220`；`src/engine/actions.rs:1404-1466`、`2599-2623`。

#### 2.2.7 `reports`

- **业务含义**：每次尝试的最终报告（已知/未知/卡点/候选/错误/快照）。
- **字段**（`src/store.rs:137-158`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`task_id TEXT NOT NULL`、`attempt_id TEXT NOT NULL UNIQUE`、`status TEXT NOT NULL`、`summary TEXT NOT NULL DEFAULT ''`、`known_json TEXT NOT NULL DEFAULT '[]'`、`unknown_json TEXT NOT NULL DEFAULT '[]'`、`blockers_json TEXT NOT NULL DEFAULT '[]'`、`candidates_json TEXT NOT NULL DEFAULT '[]'`、`error TEXT`、`snapshot_id TEXT`、`late INTEGER NOT NULL DEFAULT 0`、`processed_round INTEGER`、`processed_run_id TEXT`、`observer_processed INTEGER NOT NULL DEFAULT 0`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`task_id`/`attempt_id`/`snapshot_id` 无外键。
- **唯一性约束**：`attempt_id UNIQUE`（保证一次尝试最多一份报告）。
- **版本字段**：无。
- **时间字段**：`created_at`。
- **数据来源**：`finalize_attempt_tx` 插入（`src/store.rs:4040-4061`）；启动恢复/取消路径插入中断/取消报告（`src/store.rs:2308-2321`、`2524-2528`、`2865-2869`）；`actions.rs:1421` 取消报告。
- **允许的修改方式**：`processed_round`、`processed_run_id`、`observer_processed` 可更新（`src/engine/rounds.rs:1877-1882`、`src/engine/mod.rs:1106-1109`、`src/engine/actions.rs:1156-1159`、`src/store.rs:2179-2182`）；报告内容字段无更新路径。
- **删除及保留策略**：无删除 API；随题目级联删除。
- **权威/派生**：报告内容是权威原始记录；`report_digests` 是其派生缓存。
- **证据**：`src/store.rs:137-158`、`3948-4220`。

#### 2.2.8 `report_digests`

- **业务含义**：报告的结构化摘要缓存，供 `read_evidence(kind=report)` 和读取工具使用。
- **字段**（`src/store.rs:160-167`）：`report_id TEXT PK REFERENCES reports(id) ON DELETE CASCADE`、`problem_id TEXT NOT NULL`、`task_id TEXT NOT NULL`、`digest_json TEXT NOT NULL`、`created_at TEXT NOT NULL`。
- **主键**：`report_id`。
- **外键**：`report_id -> reports(id) ON DELETE CASCADE`；`problem_id`/`task_id` 无外键。
- **唯一性约束**：主键。
- **版本字段**：无。
- **时间字段**：`created_at`。
- **数据来源**：`finalize_attempt_tx` 同事务写入（`src/store.rs:4069-4084`）；`backfill_report_digests` 启动回填（`src/store.rs:807-901`）。
- **允许的修改方式**：`INSERT OR REPLACE`（`src/store.rs:788-805`、`888-898`）；无删除。
- **权威/派生**：派生缓存；权威来源是 `reports`。
- **证据**：`src/store.rs:160-167`、`752-901`、`4069-4084`。

#### 2.2.9 `messages`

- **业务含义**：人类追问/目标更新消息；通过 `request_id` 幂等。
- **字段**（`src/store.rs:169-183`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`request_id TEXT UNIQUE`、`request_hash TEXT`、`role TEXT NOT NULL DEFAULT 'user'`、`kind TEXT NOT NULL`、`content TEXT NOT NULL`、`force_redo INTEGER NOT NULL DEFAULT 0`、`grant_retry INTEGER NOT NULL DEFAULT 0`、`processed_round INTEGER`、`reused_conclusion_id TEXT`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`。
- **唯一性约束**：`request_id UNIQUE`。
- **版本字段**：无。
- **时间字段**：`created_at`。
- **数据来源**：`post_message`、`update_target`（`src/engine/actions.rs:1524-1806`）。
- **允许的修改方式**：仅 `processed_round` 更新（`src/engine/rounds.rs:1883-1888`）；内容不可改。
- **权威/派生**：权威人类输入。
- **证据**：`src/store.rs:169-183`；`src/engine/actions.rs:1524-1806`。

#### 2.2.10 `conclusions`

- **业务含义**：每轮决策的结论记录；支持按 `context_digest` + 改写请求复用。
- **字段**（`src/store.rs:185-198`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`run_id TEXT`、`round_no INTEGER`、`content TEXT NOT NULL`、`facts_json TEXT NOT NULL DEFAULT '[]'`、`evidence_json TEXT NOT NULL DEFAULT '[]'`、`reused_from TEXT`、`request_text TEXT`、`context_digest TEXT`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`run_id` 无外键。
- **唯一性约束**：无。
- **版本字段**：无；`round_no` 是轮次。
- **时间字段**：`created_at`。
- **数据来源**：`commit_round_tx`（`src/engine/rounds.rs:2214-2256`）；`post_message` 复用路径（`src/engine/actions.rs:1607-1657`）。
- **允许的修改方式**：仅插入；无更新/删除。
- **权威/派生**：历史输出记录（权威保存模型结论）；`facts_json` 是当时 `state_json` 的事实快照。
- **证据**：`src/store.rs:185-198`；`src/engine/rounds.rs:2214-2256`；`src/engine/actions.rs:1489-1657`。

#### 2.2.11 `knowledge_items`

- **业务含义**：规范化知识条目（fact / assumption / excluded）及其生命周期状态。
- **字段**（`src/store.rs:200-214`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`kind TEXT NOT NULL`、`text TEXT NOT NULL`、`status TEXT NOT NULL DEFAULT 'active'`、`confidence TEXT NOT NULL DEFAULT 'medium'`、`verify_by TEXT`、`created_round INTEGER`、`updated_round INTEGER`、`supersedes TEXT`、`created_at TEXT NOT NULL`、`updated_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`supersedes` 无外键。
- **唯一性约束**：无（仅主键）；去重由应用层 `insert_knowledge_item_tx` 实现。
- **版本字段**：无；`created_round`/`updated_round` 是轮次，不是版本号。
- **时间字段**：`created_at`、`updated_at`。
- **数据来源**：`commit_round_tx`（结构化 `state_updates` 或旧版列表同步，`src/engine/rounds.rs:2064-2196`）；`backfill_knowledge_items`（`src/store.rs:903-950`）。
- **允许的修改方式**：插入（`insert_knowledge_item_tx`，`src/store.rs:549-610`）；状态更新（`update_knowledge_status_tx`，`src/store.rs:612-626`，仅 `active -> superseded/retracted`）；`text`/`kind`/`confidence`/`verify_by` 无更新路径。
- **删除及保留策略**：无删除 API；随题目级联删除；历史条目通过状态保留。
- **权威/派生**：当前设计中的规范化权威知识表；但内容由模型输出派生，且与 `problems.state_json` 并存。
- **证据**：`src/store.rs:200-224`、`549-749`、`903-950`；`src/engine/rounds.rs:2064-2196`。

#### 2.2.12 `knowledge_evidence`

- **业务含义**：知识条目到来源对象的引用。
- **字段**（`src/store.rs:216-224`）：`knowledge_id TEXT NOT NULL REFERENCES knowledge_items(id) ON DELETE CASCADE`、`evidence_kind TEXT NOT NULL`、`evidence_id TEXT NOT NULL`、`material_version_id TEXT`、`created_at TEXT NOT NULL`。
- **主键**：复合主键 `(knowledge_id, evidence_kind, evidence_id)`。
- **外键**：`knowledge_id -> knowledge_items(id) ON DELETE CASCADE`；`evidence_id` 无外键（多态引用）。
- **唯一性约束**：复合主键。
- **版本字段**：`material_version_id` 仅在 `evidence_kind='material'` 时写入（`src/store.rs:531`）。
- **时间字段**：`created_at`。
- **数据来源**：`add_knowledge_evidence_tx`（`src/store.rs:519-539`），由 `insert_knowledge_item_tx` 和 `sync_knowledge_from_lists_tx` 调用。
- **允许的修改方式**：`INSERT OR IGNORE`；无更新/删除（除级联）。
- **权威/派生**：权威引用关系；但引用目标多态、部分类型无表校验。
- **证据**：`src/store.rs:216-224`、`467-539`。

#### 2.2.13 `decision_runs`

- **业务含义**：每轮决策的审计记录（输入快照、计划、状态、用量、错误）。
- **字段**（`src/store.rs:226-246`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`round_no INTEGER NOT NULL`、`status TEXT NOT NULL`、`mode TEXT NOT NULL`、`target_revision INTEGER NOT NULL`、`input_revision INTEGER NOT NULL`、`control_epoch INTEGER NOT NULL`、`retry_granted INTEGER NOT NULL DEFAULT 0`、`report_ids_json TEXT NOT NULL DEFAULT '[]'`、`message_ids_json TEXT NOT NULL DEFAULT '[]'`、`plan_json TEXT`、`error_code TEXT`、`error_message TEXT`、`usage_json TEXT`、`started_at TEXT NOT NULL`、`finished_at TEXT`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`。
- **唯一性约束**：`UNIQUE(problem_id, round_no)`。
- **版本字段**：`target_revision`、`input_revision`、`control_epoch`、`round_no`。
- **时间字段**：`started_at`、`finished_at`。
- **数据来源**：`run_round` 插入 `running`（`src/engine/rounds.rs:593-660`）；`commit_round_tx` 更新 `committed/aborted/stale`（`src/engine/rounds.rs:1829-1831`、`1850-1852`、`2287-2289`）；`handle_round_failure` 更新 `failed/aborted`（`src/engine/rounds.rs:2525-2538`）；启动恢复标记 `interrupted`（`src/store.rs:2350-2374`）。
- **允许的修改方式**：状态、计划、错误、用量、完成时间；无删除。
- **权威/派生**：权威审计记录；`plan_json` 是模型原始计划（经校验后）。
- **证据**：`src/store.rs:226-246`；`src/engine/rounds.rs:593-660`、`1784-2320`、`2427-2658`。

#### 2.2.14 `candidates`

- **业务含义**：疑似 Flag 候选及人工确认/排除状态。
- **字段**（`src/store.rs:248-263`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`candidate_key TEXT NOT NULL`、`value TEXT NOT NULL`、`normalized_value TEXT NOT NULL`、`status TEXT NOT NULL DEFAULT 'pending'`、`material_versions_json TEXT NOT NULL DEFAULT '[]'`、`sources_json TEXT NOT NULL DEFAULT '[]'`、`first_seen_at TEXT NOT NULL`、`updated_at TEXT NOT NULL`、`decided_at TEXT`、`decision_note TEXT`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`。
- **唯一性约束**：`UNIQUE(problem_id, candidate_key)`。
- **版本字段**：无；`material_versions_json` 记录材料版本 ID 列表。
- **时间字段**：`first_seen_at`、`updated_at`、`decided_at`。
- **数据来源**：`ingest_candidates`（Observer，`src/store.rs:1957-2114`）；`decide_candidate`（HTTP，`src/engine/actions.rs:2164-2258`）；`candidate_decision`（Store 方法，仅测试调用，`src/store.rs:1900-1954`）。
- **允许的修改方式**：`status`、`decided_at`、`decision_note`、`updated_at`、`sources_json`、`updated_at`；无删除。
- **权威/派生**：候选值/状态是权威；`sources_json` 是检测时的来源快照（派生）。
- **证据**：`src/store.rs:248-263`、`1900-2114`；`src/engine/actions.rs:2164-2258`。

#### 2.2.15 `candidate_events`

- **业务含义**：候选检测事件幂等台账（按 `problem_id + event_id` 去重）。
- **字段**（`src/store.rs:265-271`）：`problem_id TEXT NOT NULL`、`event_id TEXT NOT NULL`、`candidate_id TEXT NOT NULL`、`created_at TEXT NOT NULL`。
- **主键**：复合主键 `(problem_id, event_id)`。
- **外键**：无。
- **唯一性约束**：复合主键。
- **版本字段**：无。
- **时间字段**：`created_at`。
- **数据来源**：`ingest_candidates` 插入（`src/store.rs:2050-2053`、`2080-2083`）。
- **允许的修改方式**：仅插入。
- **权威/派生**：幂等台账。
- **证据**：`src/store.rs:265-271`、`1974-1992`、`2050-2083`。

#### 2.2.16 `snapshots`

- **业务含义**：尝试工作区快照的索引；文件与清单在磁盘。
- **字段**（`src/store.rs:273-286`）：`id TEXT PK`、`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`task_id TEXT NOT NULL`、`attempt_id TEXT NOT NULL`、`attempt_no INTEGER NOT NULL`、`status TEXT NOT NULL DEFAULT 'ready'`、`manifest_path TEXT NOT NULL`、`file_count INTEGER NOT NULL`、`total_bytes INTEGER NOT NULL`、`material_versions_json TEXT NOT NULL DEFAULT '[]'`、`created_at TEXT NOT NULL`。
- **主键**：`id`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`；`task_id`/`attempt_id` 无外键。
- **唯一性约束**：无（仅主键）。
- **版本字段**：`attempt_no`；清单内有 `format_version`（`src/types.rs:1996`）。
- **时间字段**：`created_at`。
- **数据来源**：`finalize_attempt_tx` 插入（`src/store.rs:4021-4037`）；`restore_snapshot` 读取；`reconcile_startup` 可标记 `invalid`（`src/engine/mod.rs:603-609`）。
- **允许的修改方式**：`status` 可更新（`src/store.rs:1542-1553`）；其他字段无更新。
- **删除及保留策略**：无删除 API；启动对账清理未索引临时/孤儿目录（`src/snapshots/mod.rs:1244-1360`）；索引行不删除。
- **权威/派生**：索引是权威；文件与清单是快照内容。
- **证据**：`src/store.rs:273-286`、`4021-4037`；`src/snapshots/mod.rs:330-415`、`765-892`、`1244-1360`。

#### 2.2.17 `events`

- **业务含义**：按题目递增序号的事件流，用于 SSE、刷新补取和审计。
- **字段**（`src/store.rs:288-296`）：`problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE`、`seq INTEGER NOT NULL`、`event_id TEXT NOT NULL`、`type TEXT NOT NULL`、`payload_json TEXT NOT NULL`、`created_at TEXT NOT NULL`。
- **主键**：复合主键 `(problem_id, seq)`。
- **外键**：`problem_id -> problems(id) ON DELETE CASCADE`。
- **唯一性约束**：复合主键；`event_id` 由 `evt_<problem_id>_<seq>` 生成（`src/store.rs:1043`），无独立唯一约束。
- **版本字段**：`seq` 是事件序号。
- **时间字段**：`created_at`。
- **数据来源**：`append_event_tx`（`src/store.rs:1024-1072`），在各业务事务内调用。
- **允许的修改方式**：仅追加；`event_retention` 配置时按题目删除旧事件（`src/store.rs:1048-1060`）。
- **删除及保留策略**：`event_retention: Option<usize>`；`None` 不裁剪；`Some(n)` 保留最近 n 条（`n.max(1)`），更新 `problems.min_event_seq`；`list_events` 在 `after + 1 < min_event_seq` 或 `after > last_event_seq` 时返回 `410 history_expired`（`src/store.rs:1074-1105`）。
- **权威/派生**：审计/通知日志；不是业务状态的唯一来源，但部分历史只能从事件追溯。
- **证据**：`src/store.rs:288-296`、`1024-1105`；`src/config.rs:519`、`559`、`758`、`887-888`。

#### 2.2.18 `idempotency_requests`

- **业务含义**：控制/重试/恢复/候选决策等请求的幂等台账。
- **字段**（`src/store.rs:298-304`）：`request_id TEXT PK`、`scope TEXT NOT NULL`、`problem_id TEXT NOT NULL`、`payload_hash TEXT NOT NULL`、`created_at TEXT NOT NULL`。
- **主键**：`request_id`。
- **外键**：无。
- **唯一性约束**：主键。
- **版本字段**：无。
- **时间字段**：`created_at`。
- **数据来源**：`record_idempotency_tx`（`src/engine/actions.rs:1332-1364`）。
- **允许的修改方式**：仅插入；无删除。
- **权威/派生**：幂等台账。
- **证据**：`src/store.rs:298-304`；`src/engine/actions.rs:1332-1364`、`1847-1853`、`2337-2339`、`2525-2527`、`2199-2201`。

#### 2.2.19 `problem_restarts`

- **业务含义**：按表名推测用于记录题目重启时间；**代码中无任何读写调用**。
- **字段**（`src/store.rs:306-309`）：`problem_id TEXT PK`、`restarted_at TEXT NOT NULL`。
- **主键**：`problem_id`。
- **外键**：无。
- **唯一性约束**：主键。
- **版本/时间**：`restarted_at`。
- **数据来源/修改**：无。
- **权威/派生**：**仅定义未使用**。
- **证据**：`src/store.rs:306-309`；全仓 `grep problem_restarts` 仅命中建表语句。

### 2.3 其他重要状态管理数据（非 SQLite）

| 数据 | 位置 | 说明 | 证据 |
| --- | --- | --- | --- |
| 附件原始内容 | `<data_dir>/blobs/<sha256>` | 内容寻址、只读源；attempt 工作区复制 | `src/store.rs:2415-2417`；`src/executor/prepare.rs:585-665` |
| Attempt 工作区/日志 | `<data_dir>/problems/<pid>/attempts/<aid>/workspace`、`attempt.log` | 每次尝试独立副本 | `src/engine/actions.rs:1936-1938`；`src/executor/prepare.rs:138-288` |
| 快照目录 | `<data_dir>/problems/<pid>/snapshots/<sid>/` + `manifest.json` | 清单含文件哈希/大小/材料版本 | `src/snapshots/mod.rs:330-415`；`src/types.rs:1987-1997` |
| 主配置 | `~/.config/baton/config.toml`（或 `--config`/`BATON_CONFIG`） | 原子写入、0600 | `src/config.rs:2453-2455`；`src/config_api.rs:1429-1474` |
| 工具配置 | `tools.toml`、`ssh_hosts.toml` | 与主配置同目录，原子写入、0600 | `src/tools/store.rs:299-307` |
| 模型方案 | `model_profiles.toml` | 与主配置同目录，原子写入、0600 | `src/config_profiles.rs:57-60`、`666-711` |
| 嵌入服务日志 | `<data_dir>/embedding-service.log`（默认） | 自动拉起子进程日志 | `src/embedding_service.rs`；`docs/ACCEPTANCE.md:858-871` |
| 数据目录锁 | `<data_dir>/.baton.lock` | `flock` 独占 | `src/engine/mod.rs:42-77` |

---

## 3. 现有权威数据来源

### 3.1 逐项回答

1. **当前 Baton State 的确切定义是什么？**
   源码中没有名为 `BatonState` 的结构体或表。实际“状态”由以下部分组成：
   - `problems` 行：工程定义（`title`/`target`/`target_revision`）、控制状态（`status`/`control_version`/`control_epoch`/`waiting_json`/`outcome`/`completion_json`）、预算/用量（`budget_json`/`usage_json`/`cost_spent_usd`/`workflow_calls`/`external_calls`）、修订号（`input_revision`/`decided_revision`/`retry_granted`/`model_retry_count`）、兼容知识摘要（`state_json`）。
   - 业务表：`materials`、`tasks`、`task_attempts`、`reports`、`messages`、`conclusions`、`candidates`、`snapshots`、`fingerprints`。
   - 规范化知识：`knowledge_items` + `knowledge_evidence`。
   - 审计/事件：`decision_runs`、`events`、`report_digests`。
   - 文件：blobs、attempt 工作区/日志、快照文件。
   证据：`src/store.rs:22-310`、`src/types.rs:1228-1259`、`src/store.rs:1765-1838`。

2. **是否存在统一的 Baton State 数据结构？**
   **不存在。** `ProblemState`（`src/types.rs:1626-1658`）是 API 聚合视图，不是持久化结构；`ProblemRecord`（`src/store.rs:333-357`）只对应 `problems` 行；`DecisionContext`（`src/types.rs:1228-1259`）是决策输入视图。三者字段不同，且 `ProblemState` 同时暴露 `state: FactStateView`（来自 `state_json`）和 `knowledge: Vec<KnowledgeItemView>`（来自 `knowledge_items`），没有统一合并逻辑（`src/store.rs:1806-1826`）。

3. **`problems.state_json` 的实际用途是什么？**
   - 存储旧版 `FactState { facts, assumptions, excluded }` 字符串数组（`src/types.rs:1084-1091`）。
   - 创建题目时初始化为空数组（`src/store.rs:1226-1253`）。
   - 每轮提交时写入（`src/engine/rounds.rs:2258-2284`）：
     - 有 `state_updates` 时，从 `knowledge_items` 中 `status='active'` 的条目派生（facts 最多 300 条，assumptions/excluded 不设上限但按文本去重，`src/engine/rounds.rs:2162-2180`）。
     - 无 `state_updates` 时，由旧版合并逻辑生成（facts = `merge_unique(old_state.facts, plan.facts, 300)`；assumptions = `dedup_preserve(plan.assumptions)`；excluded = `merge_unique(old_state.excluded, plan.excluded, 300)`，`src/engine/rounds.rs:2181-2196`）。
   - 被 `load_state_with_record` 读取为 API 的 `state` 字段（`src/store.rs:1821-1825`）。
   - 被 `build_decision_context` 读取为 `DecisionContext.state`（`src/engine/rounds.rs:1629-1633`）。
   - 被旧版路径作为下一轮合并的基线（`src/engine/rounds.rs:2067`、`2182-2184`）。
   - 被 `backfill_knowledge_items` 读取用于旧库回填（`src/store.rs:903-950`）。
   - 被 `workflow/llm.rs` 压缩为上下文中的 `state`（`src/workflow/llm.rs:771-790`）。

4. **`knowledge_items` 与 `state_json` 谁具有最终解释权？**
   **没有单一最终解释权，取决于路径：**
   - 有 `state_updates` 的轮次：`knowledge_items` 是写入口，`state_json` 从其派生（`src/engine/rounds.rs:2068-2180`）。此时 `knowledge_items` 是事实上的权威。
   - 无 `state_updates` 的旧版轮次：`state_json` 的旧值参与合并（`src/engine/rounds.rs:2182-2184`），并同步写入 `knowledge_items`（`src/store.rs:694-749`）。此时 `state_json` 是输入基线，`knowledge_items` 是镜像。
   - API 与决策上下文同时暴露两者（`src/store.rs:1806-1826`、`src/engine/rounds.rs:1629-1639`），没有一致性校验或冲突解决；系统提示告诉模型“knowledge 是规范化条目，state 是兼容摘要”（`src/workflow/llm.rs:98`），但代码不强制。
   - `backfill_knowledge_items` 仅在 `knowledge_items` 为空时从 `state_json` 回填（`src/store.rs:919-926`）；若两者已不一致，不会修复。
   结论：**在结构化路径下 `knowledge_items` 优先；在旧版路径下 `state_json` 参与主导；混合使用时两者都可能成为事实来源，且没有统一裁决。**

5. **数据库中的原始数据、派生数据和缓存如何区分？**
   代码中没有 `data_kind` 字段或统一分类，只能按表/字段语义区分：
   - **原始/权威**：`materials` 元数据、`blobs` 文件、`reports` 内容、`messages`、`conclusions`、`tasks`/`task_attempts`、`snapshots` 文件与清单、`candidates` 的值/人工状态、`knowledge_items`/`knowledge_evidence`（当前设计下）、`decision_runs`、`events`。
   - **派生/缓存**：`report_digests`（从 `reports` 派生）、`fingerprints`（从材料/报告 + 知识库派生）、`candidates.sources_json`（检测时来源快照）、`problems.state_json`（兼容摘要，结构化路径下从 `knowledge_items` 派生）、`problems.usage_json`/`cost_spent_usd`/`workflow_calls`/`external_calls`（用量累计）、`build_missing_groups`/`build_conflict_views`/`build_source_references`/`build_candidate_views`（读取时实时派生，不落库）。
   - **幂等/审计台账**：`material_uploads`、`idempotency_requests`、`candidate_events`、`events`。
   证据：`src/store.rs:22-310`、`752-901`、`3478-3770`、`4490-4539`、`4602-4750`；`src/engine/rounds.rs:2162-2180`。

6. **是否存在同一份业务事实具有多个独立写入口？**
   **存在，且较多：**
   - `problems.status`/`waiting_json`/`control_version`：`src/engine/actions.rs`（`1015`、`1205`、`1632`、`1672`、`1771`、`1869`、`1912`、`1962`、`1994`、`2023`、`2112`、`2436`、`2636`）、`src/engine/mod.rs`（`1125`、`1171`、`1224`）、`src/engine/rounds.rs`（`2265`、`2572`、`2632`）、`src/store.rs`（`1062`、`2391`、`3936`、`4103`、`4118`、`4188`）。
   - `problems.state_json`：`src/store.rs:1226-1253`（创建）、`src/engine/rounds.rs:2258-2284`（提交）。
   - 知识：`src/engine/rounds.rs:2064-2196`（提交）与 `src/store.rs:903-950`（启动回填）；`knowledge_items` 插入/状态更新在 `src/store.rs:549-626`。
   - 候选决策：`src/engine/actions.rs:2164-2258`（HTTP 生产路径）与 `src/store.rs:1900-1954`（仅测试调用）两套实现。
   - 用量：`src/engine/rounds.rs:2660-2667`（轮次用量）、`src/store.rs:3948-4115`（attempt finalize 用量）、`src/store.rs:1487-1504`（初始指纹等外部调用用量）、`src/engine/rounds.rs:639`（`workflow_calls` 自增）。
   - 目标：`create_problem`（初始）与 `update_target`（更新）。
   - 预算：`create_problem`（初始）与 `control` 的 `budget_adjustment`（resume/retry/restart）。
   - 快照状态：`finalize_attempt_tx` 插入、`set_snapshot_status` 更新、`reconcile_startup` 标记 invalid。
   证据：上述行号；`grep` 结果见 §2.2 各表。

7. **不同数据源发生矛盾时，当前程序采用哪个结果？**
   没有统一冲突解决器，按读取路径各自决定：
   - `state_json` vs `knowledge_items`：API/上下文同时返回两者；结构化路径以 `knowledge_items` 派生 `state_json`；旧版路径以 `state_json` 合并后镜像到 `knowledge_items`；无一致性检查（`src/store.rs:1806-1826`、`src/engine/rounds.rs:1629-1639`、`2067-2196`）。
   - `reports` vs `report_digests`：`read_evidence(kind=report)` 同时读取报告行和 digest；digest 只在 finalize/回填时生成，报告内容之后不可改，因此通常一致；若 DB 被手工修改则无校验（`src/executor/tasks.rs:3117-3200`、`src/store.rs:1649-1668`）。
   - `tasks.status` vs 最新报告：`build_task_views` 取“最新的非 late 报告”作为 `latest_report`，任务状态取 `tasks.status`；late 报告不更新任务状态（`src/store.rs:3520-3545`、`4097-4101`）。
   - `candidates.sources_json` vs 报告/日志：候选来源是检测时快照，后续报告/日志变化不会回写；`stale_material` 在读取时按当前材料版本计算（`src/store.rs:3551-3607`）。
   - `problems.waiting_json` vs `status`：多数路径在转为 `running` 时清空 `waiting_json`；`problem_from_row` 无条件解析并暴露 `waiting_reason`（`src/store.rs:2922-2979`），没有“仅 waiting_user 才返回”的约束。
   - 报告冲突：`build_conflict_views` 实时从非 late completed 报告的 `known` 中提取 `key: value`，同一 key 多个值即标记 `pending`，不落库、不自动裁决（`src/store.rs:4490-4539`）。
   - 来源聚合：`build_source_references` 实时从指纹候选和报告文本中提取 URL/来源，按规范 URL 去重，不落库（`src/store.rs:4602-4750`）。

8. **是否存在已经不再使用但仍然维护的兼容字段？**
   存在：
   - `problems.state_json`：兼容摘要，仍在维护，旧版路径仍作为输入（`src/engine/rounds.rs:2067`、`2182-2184`）。
   - `PlanOutput.facts/assumptions/excluded`：仍为必填字段（`src/types.rs:1064-1074`、`src/workflow/validate.rs:25-70`），即使使用 `state_updates` 也要输出（系统提示 `src/workflow/llm.rs:101`）。
   - `materials.upload_request_id`：写入但全仓无读取（`src/store.rs:55`、`1262`、`1381`）。
   - `fingerprints.query_json`：始终写入 `"null"`，无读取（`src/store.rs:89`、`1440`、`1476`）。
   - `problem_restarts` 表：仅建表，无读写（`src/store.rs:306-309`）。
   - `Store::candidate_decision`：仅测试调用，生产走 `AppState::decide_candidate`（`src/store.rs:1900-1954`；`src/engine/actions.rs:2164-2258`）。
   - `Store::event_bus_sender`：标注 `#[allow(dead_code)]`（`src/store.rs:1107-1110`）。
   - `reports.processed_run_id`：写入但无读取（`src/engine/rounds.rs:1879`、`src/engine/mod.rs:1107`；`grep` 无读取）。
   - `conclusions.reused_from`：写入并暴露在 `ConclusionView`，但不参与逻辑判断（`src/store.rs:193`、`3309-3324`；`src/types.rs:1510`）。
   - `problems.model_retry_count`：持久化并内部使用，但未出现在 `ProblemView` API（`docs/ACCEPTANCE.md:508` 也说明未暴露）。

### 3.2 权威来源对照表

| 信息类别 | 权威来源 | 可写入口 | 派生视图/缓存 | 一致性保障 |
| --- | --- | --- | --- | --- |
| 工程标题 | `problems.title` | `create_problem`（`src/store.rs:1226-1253`） | 无 | 无更新路径；创建事务 |
| 工程目标 | `problems.target` + `target_revision` | `create_problem`、`update_target`（`src/engine/actions.rs:1704-1806`） | `messages(kind=target_update)`、`events(target_updated)`、`decision_runs.target_revision` | `target_revision` 用于丢弃旧轮次（`src/engine/rounds.rs:1848-1867`）；无 `expected_control_version` 检查 |
| 控制状态 | `problems.status`、`control_version`、`control_epoch` | `actions.rs`/`mod.rs`/`rounds.rs`/`store.rs` 多处 SQL | `events(control_changed/waiting/problem_finished)`、`decision_runs` | `control_version` 乐观锁（可选 `expected_control_version`）；`control_epoch` 丢弃旧轮次；无统一入口 |
| 等待原因 | `problems.waiting_json` | `transition_to_waiting`、`handle_round_failure`、`actions.rs` 各控制/自动恢复路径、`store.rs` 恢复 | `events(waiting)`、`ProblemView.waiting_reason` | 仅 `running -> waiting_user` 时写入；转为 running 时清空；无独立历史表 |
| 完成结果 | `problems.outcome`、`completion_json` | `control(finish)`（`src/engine/actions.rs:2037-2131`） | `events(problem_finished)` | 与状态同事务；`restart`/`restore` 清空 |
| 预算 | `problems.budget_json` | `create_problem`、`control(budget_adjustment)`（`src/engine/mod.rs:801-863`） | `BudgetView`（读取时计算 elapsed/limit） | 同事务；无历史值；`max_wall_seconds` 变更重置 `window_started_at` |
| 用量/费用 | `problems.usage_json`、`cost_spent_usd`、`workflow_calls`、`external_calls` | `add_usage_tx`、`run_round` 自增、`record_usage` | `UsageView` | 同事务累加；`usage_json` 与列并存 |
| 附件元数据 | `materials` | `create_problem`、`add_materials` | `MaterialView`、`probe_json` | 唯一约束；同 `(filename, sha256)` 去重；`share_allowed` 可升级 |
| 附件内容 | `<data_dir>/blobs/<sha256>` | `write_blob_atomic`/`write_prepared_blob`（`src/engine/actions.rs:217-331`、`512-527`） | 工作区副本、快照副本 | 内容寻址；写入先于 DB 事务；无 DB 引用计数/清理 |
| 任务定义/状态 | `tasks`、`task_attempts` | `commit_round_tx`、`retry_task`、`apply_material_effects`、`restore_snapshot`、`claim_next_attempt_excluding`、`finalize_attempt_tx` | `TaskView`、`AttemptView`、`events` | `UNIQUE(problem_id, dedupe_key)`、`UNIQUE(task_id, attempt_no)`；状态同事务 |
| 报告 | `reports` | `finalize_attempt_tx`、取消/恢复路径 | `report_digests`、`ReportView`、`ReportDigest` | `attempt_id UNIQUE`；finalize 幂等；digest 同事务 |
| 人类消息 | `messages` | `post_message`、`update_target` | `MessageView`、`events(message_added)` | `request_id UNIQUE`；幂等检查 |
| 结论 | `conclusions` | `commit_round_tx`、`post_message` 复用 | `ConclusionView`、`events(conclusion_added)` | 仅追加；`context_digest` 复用 |
| 规范化知识 | `knowledge_items` + `knowledge_evidence` | `commit_round_tx`、`backfill_knowledge_items` | `ProblemState.knowledge`、`DecisionContext.knowledge`、`state_json`（结构化路径） | 应用层去重；无唯一约束；无版本/操作者；与 `state_json` 无强制一致 |
| 兼容知识摘要 | `problems.state_json` | `create_problem`、`commit_round_tx` | `ProblemState.state`、`DecisionContext.state` | 结构化路径从 `knowledge_items` 派生；旧版路径从旧值合并；无校验 |
| 候选 | `candidates` + `candidate_events` | `ingest_candidates`、`decide_candidate` | `CandidateView`、`events(candidate_*)` | `UNIQUE(problem_id, candidate_key)`；事件幂等；`sources_json` 只增 |
| 快照 | `snapshots` 索引 + 磁盘清单/文件 | `finalize_attempt_tx`、`set_snapshot_status` | `SnapshotView`、`SnapshotDetailResponse` | 清单哈希/大小/身份校验；启动对账；跨题拒绝 |
| 决策审计 | `decision_runs` | `run_round`、`commit_round_tx`、`handle_round_failure`、启动恢复 | `DecisionRunView` | `UNIQUE(problem_id, round_no)`；状态更新同事务 |
| 事件流 | `events` | `append_event_tx` | SSE/`EventsResponse` | 同事务追加；序号主键；可裁剪；无操作者 |
| 幂等台账 | `idempotency_requests`、`material_uploads`、`candidate_events` | 各请求入口 | 无 | 主键/唯一约束；同事务 |

---

## 4. 五个逻辑领域的实际实现

### 4.1 Project 现状

#### 4.1.1 字段检查

| 字段 | 是否存在 | 存储位置 | 初始值 | 修改权限/入口 | 修改条件 | 版本递增语义 | 并发保护 | 历史保留 | 旧接口兼容 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `title` | 是 | `problems.title` | 由请求提供或 `derive_title` 从 target/文件名派生（`src/engine/actions.rs:199-215`、`821-829`） | 仅创建 | 无更新路径 | 无 | 创建事务 | 仅 `problem_created` 事件含 title；无修改历史 | 无 |
| `target` | 是 | `problems.target` | 创建请求 | `create_problem`、`update_target` | 题目未结束/未 stopping；`update_target` 拒绝 `completed/ended/stopping`（`src/engine/actions.rs:1749-1757`） | `target_revision` +1 | 无 `expected_control_version`；仅 `request_id` 幂等；单连接串行 | 新值在 `messages(kind=target_update)`；旧值不保存（初始 target 不在 messages）；`events(target_updated)` 只含新 revision | 无 |
| `target_revision` | 是 | `problems.target_revision` | 1 | `update_target` | 同上 | 每次目标更新 +1 | 轮次提交时比对，不一致则 `stale` 丢弃（`src/engine/rounds.rs:1848-1867`） | 旧值在 `decision_runs.target_revision` | 无 |
| `project_revision` | **否** | — | — | — | — | — | — | — | — |
| `control_version` | 是 | `problems.control_version` | 1 | 控制动作/状态转换/自动恢复/失败等待等（多处 SQL） | 状态或控制变化时 +1 | 每次控制/状态转换 +1；消息/目标/材料上传仅在自动恢复时 +1 | 可选 `expected_control_version` 检查（`src/engine/actions.rs:1857-1860`、`2343-2346`、`2531-2534`）；无检查时最后写入者胜 | 旧值仅在 `events(control_changed)` / `decision_runs` 间接可见 | 无 |
| `input_revision` | 是 | `problems.input_revision` | 1 | `post_message`、`update_target`、`apply_material_effects`、`finalize_attempt_tx`（非 late）、`control(resume/retry/restart)`、`retry_task` 等 | 新输入/状态恢复时 +1 | 单调递增；用于与 `decided_revision` 比较触发决策 | 单连接事务；无独立乐观锁 | 旧值在 `decision_runs.input_revision` | 无 |
| `decided_revision` | 是 | `problems.decided_revision` | 0 | `commit_round_tx`、`suppress_waiting_reports`、`apply_material_effects`（requeue 无 pending 时） | 提交/消费输入时设置 | 设置为已消费的 `input_revision` | 同事务 | 旧值在 `decision_runs.input_revision` | 无 |
| `scope` | **否**（仅工具 `ToolScope` 有同名概念） | — | — | — | — | — | — | — | — |
| `constraints` | **否** | — | — | — | — | — | — | — | — |
| `acceptance_criteria` | **否** | — | — | — | — | — | — | — | — |
| `stop_conditions` | **否** | — | — | — | — | — | — | — | — |
| `budget` | 是（`budget_json`） | `problems.budget_json` | `BudgetState::initial(max_cost_usd, max_wall_seconds, now)`（`src/store.rs:313-330`、`src/engine/actions.rs:867-887`） | `create_problem`、`control` 的 `budget_adjustment` | 调整后不得仍超限（`src/engine/mod.rs:801-863`） | 无版本号；`max_wall_seconds` 变更时重置 `window_started_at` | 同事务；`expected_control_version` 可选 | 仅 `control_changed` 事件含 `budget_adjusted` 布尔，不保存旧值 | 无 |

#### 4.1.2 版本来源冲突

存在四个并行的“版本/修订”概念，且没有统一语义：

| 概念 | 递增时机 | 用途 | 冲突风险 |
| --- | --- | --- | --- |
| `target_revision` | `update_target` | 丢弃旧目标下的决策轮次 | 与 `control_version` 独立；目标更新不递增 `control_version`（除非自动恢复），页面若只比较 `control_version` 可能看不到目标变化 |
| `control_version` | 控制动作/状态转换/自动恢复/失败等待 | UI 乐观锁（`expected_control_version`） | 消息/目标/材料上传不递增（除非自动恢复），因此“控制版本”不等于“所有状态变化版本” |
| `control_epoch` | `stop`、`restart`、`finish` | 丢弃旧控制纪元下的决策轮次 | `pause`/`resume`/`retry` 不递增；与 `control_version` 语义不同 |
| `input_revision` / `decided_revision` | 新输入/消费输入 | 决定是否需要新决策轮次 | 与 `control_version` 独立；`restore_snapshot` 不递增 `input_revision`，但会改变状态/尝试 |

**关键结论**：不存在 `project_revision`；工程定义的“版本”实际由 `target_revision`（目标）+ `control_version`（控制）+ `control_epoch`（控制纪元）+ `input_revision`（输入）拼凑，四者语义不同、递增条件不同，且没有统一的工程定义历史表。`update_target` 没有 `expected_control_version` 参数（`src/types.rs:1906-1913`），并发目标更新只能靠单连接串行和 `request_id` 幂等，不能检测“页面基于旧版本提交”。

#### 4.1.3 旧接口兼容逻辑

- 旧版 `PlanOutput` 仍要求 `facts`/`assumptions`/`excluded` 字符串数组（`src/types.rs:1064-1074`；`src/workflow/validate.rs:25-70`）。
- 旧版状态同步 `sync_knowledge_from_lists_tx` 仍维护（`src/store.rs:694-749`）。
- `problems.state_json` 仍维护（`src/engine/rounds.rs:2258-2284`）。
- `Store::candidate_decision` 保留但仅测试使用（`src/store.rs:1900-1954`）。
- `problem_restarts` 表保留但未使用（`src/store.rs:306-309`）。
- `fingerprints.query_json` 列保留但始终写 `null`（`src/store.rs:89`、`1440`、`1476`）。

### 4.2 Status 现状

#### 4.2.1 生命周期状态枚举及真实含义

`ProblemStatus`（`src/types.rs:41-84`）：

| 状态 | 真实含义 | 代码依据 |
| --- | --- | --- |
| `running` | 允许决策和启动任务；协调器可启动轮次、claim 排队尝试 | `src/types.rs:45`；`src/engine/mod.rs:888-905`；`src/store.rs:2459` |
| `paused` | 用户暂停决策；在途任务可完成，排队任务不启动；在途决策轮次仍可提交（`commit_round_tx` 允许 `paused`） | `src/types.rs:46-47`；`src/engine/rounds.rs:1869`；`src/store.rs:2459` |
| `stopping` | 用户请求停止；排队任务已取消，运行中任务被请求终止；等待运行中尝试结束 | `src/types.rs:48-49`；`src/engine/actions.rs:2006-2035`；`src/engine/mod.rs:881-887` |
| `stopped` | 没有运行中的任务，需显式 `restart` 或快照恢复才能继续 | `src/types.rs:50-51`；`src/engine/actions.rs:1929-1934`、`1974-2005` |
| `waiting_user` | 没有可执行事项且无新输入，等待人工补充/重试/结束；可能因缺材料、预算/时间上限、模型失败、无进展等 | `src/types.rs:52-53`；`src/engine/mod.rs:1074-1088`；`src/engine/rounds.rs:2592-2647` |
| `completed` | 人工确认已解决；终态 | `src/types.rs:54-55`；`src/engine/actions.rs:2037-2131` |
| `ended` | 人工结束但未确认解决；终态 | `src/types.rs:56-57`；`src/engine/actions.rs:2037-2131` |

`Outcome`：`solved` / `ended`（`src/types.rs:86-100`）。`WaitingCode`：`missing_material`、`awaiting_user`、`need_clarification`、`model_invalid`、`model_error`、`unconfigured`、`budget_limit`、`time_limit`、`blocked`、`no_progress`（`src/types.rs:102-147`）。

#### 4.2.2 合法转换关系（按代码实际路径）

| 从 | 到 | 触发 | 代码 |
| --- | --- | --- | --- |
| （创建） | `running` | `create_problem` | `src/engine/actions.rs:873-897`；`src/store.rs:1198-1312` |
| `running` | `paused` | `control(pause)` | `src/engine/actions.rs:1865-1886` |
| `running` | `waiting_user` | 协调器无工作/无输入、预算/时间上限、最大轮次、模型失败 | `src/engine/mod.rs:895-903`、`1074-1088`、`1142-1189`；`src/engine/rounds.rs:2592-2647` |
| `running` | `stopping` / `stopped` | `control(stop)`（有运行中尝试则 `stopping`，否则 `stopped`） | `src/engine/actions.rs:2006-2035` |
| `running` | `completed` / `ended` | `control(finish)` | `src/engine/actions.rs:2037-2131` |
| `waiting_user` | `running` | `control(resume)`、`control(retry)`、`post_message`（未达预算）、`update_target`（未达预算）、`apply_material_effects`（未达预算）、`retry_task`、`restore_snapshot` | `src/engine/actions.rs:1887-1941`、`1943-1973`、`1667-1674`、`1766-1773`、`1200-1203`、`2432-2438`、`2627-2634` |
| `waiting_user` | `paused` | `control(pause)` | `src/engine/actions.rs:1865-1886` |
| `waiting_user` | `stopping` / `stopped` | `control(stop)` | `src/engine/actions.rs:2006-2035` |
| `waiting_user` | `completed` / `ended` | `control(finish)` | `src/engine/actions.rs:2037-2131` |
| `paused` | `running` | `control(resume)` | `src/engine/actions.rs:1887-1941` |
| `paused` | `stopping` / `stopped` | `control(stop)` | `src/engine/actions.rs:2006-2035` |
| `paused` | `completed` / `ended` | `control(finish)` | `src/engine/actions.rs:2037-2131` |
| `stopping` | `stopped` | 无运行中尝试时：协调器/收尾/启动恢复 | `src/engine/mod.rs:1191-1238`；`src/store.rs:4174-4201`、`2375-2402` |
| `stopping` | `completed` / `ended` | `control(finish)`（代码未禁止） | `src/engine/actions.rs:2037-2131` |
| `stopped` | `running` | `control(restart)`、`restore_snapshot` | `src/engine/actions.rs:1974-2005`、`2627-2634` |
| `stopped` | `completed` / `ended` | `control(finish)`（代码未禁止） | `src/engine/actions.rs:2037-2131` |
| `completed` / `ended` | — | 终态；`finish` 幂等返回；`stop`/`post_message`/`update_target`/`upload_materials`/`restore_snapshot` 拒绝 | `src/engine/actions.rs:2009-2010`、`1573-1586`、`1749-1757`、`934-939`、`2477-2482` |

**注意**：`pause` 在 `paused` 状态是 no-op（`src/engine/actions.rs:1880-1885`）；`resume` 在 `running` 是 no-op（`1888-1889`）；`stop` 在 `stopping/stopped` 是 no-op（`2007-2008`）；`finish` 在 `completed/ended` 是 no-op（`2038-2039`）。`stopping -> completed/ended` 和 `stopped -> completed/ended` 未被禁止，属于代码允许但语义上可能意外的转换。

#### 4.2.3 数据一致性角度回答

1. **当前状态由谁维护？**
   由 Engine 的 `actions.rs`（控制/消息/目标/材料/重试/恢复）、`mod.rs`（协调器等待/停止转换）、`rounds.rs`（提交/失败等待）以及 `store.rs`（启动恢复、attempt 收尾、事件追加）共同维护。没有单一状态机函数；`problems` 行的 `status` 被多处 SQL 直接 `UPDATE`。
2. **状态变化是否具有统一入口？**
   **没有。** 只有 `transition_to_waiting`（`src/engine/mod.rs:1142-1189`）和 `transition_stopping_to_stopped`（`1191-1238`）是专用转换函数；其余转换分散在 `control` 的 `match`、`post_message`/`update_target`/`apply_material_effects`/`retry_task`/`restore_snapshot`、`commit_round_tx`、`handle_round_failure`、`finalize_attempt_tx`、`boot_recover_attempts` 中。
3. **当前状态和历史状态如何区分？**
   当前状态只在 `problems.status`；历史状态没有独立表，只能从 `events`（`control_changed`/`waiting`/`problem_finished`/`round_*`）、`decision_runs`、`messages`、`conclusions` 间接还原。`events` 可被裁剪，裁剪后历史不完整。
4. **暂停原因是否持久化？**
   `waiting_json` 持久化等待原因（`src/engine/mod.rs:1169-1172`、`src/engine/rounds.rs:2630-2633`），但 `control(pause)` 会把 `waiting_json` 置空（`src/engine/actions.rs:1869`）。因此从 `waiting_user` 暂停后，等待原因在 `problems` 中丢失；`events(waiting)` 仍保留（若未被裁剪），任务/报告中的缺材料 blocker 仍保留。
5. **恢复运行是否会清除尚未解决的阻塞？**
   `resume`/`retry`/`restart`/自动恢复都会清空 `waiting_json`（`src/engine/actions.rs:1912`、`1962`、`1994`、`1672`、`1771`、`1205`、`2436`、`2636`）。任务级 `tasks.status='waiting_material'` 和 `reports.blockers_json` 不会被清除；`build_missing_groups` 会从任务/报告/材料实时重新计算缺材料组（`src/store.rs:3611-3695`）。因此阻塞并未在数据层清除，但项目级等待原因被清除并可能重新生成。`resume` 从 `waiting_user` 会设置 `retry_granted=1` 并递增 `input_revision`（`src/engine/actions.rs:1902-1907`），协调器会因此启动一轮决策（`retry_granted` 绕过缺材料报告抑制，`src/engine/mod.rs:995`），即使阻塞只是缺材料。
6. **服务重启后哪些状态能够恢复？**
   - 持久化状态（`problems`、`tasks`、`task_attempts`、`reports`、`knowledge_items`、`candidates`、`snapshots` 等）保留。
   - `boot_recover_attempts` 将 `running` 的 attempt 标为 `interrupted`，生成/复用中断报告；将 `running` 的 `decision_runs` 标为 `interrupted`；将无运行中尝试的 `stopping` 题目转为 `stopped`（`src/store.rs:2261-2409`）。
   - `recover_startup` 校验快照索引、清理临时/孤儿快照目录、取消已停止/结束题目的排队尝试、对 `running` 题目重新应用材料效果（`src/engine/mod.rs:593-646`）。
   - 内存状态丢失：`Runtime.active_rounds`、`attempt_cancels`、`initializing`、`batch_waiters`、`batch_bypass`；正在进行的模型调用/任务执行丢失，依赖中断报告和待处理报告在重启后重新处理。
   - `waiting_user`/`paused` 状态保留；`waiting_json` 保留（除非被上述转换清空）。
7. **控制动作与状态变化原因是否明确区分？**
   部分区分：`events(control_changed)` 的 payload 含 `action`（`pause`/`resume`/`retry`/`restart`/`stop`/`finish`/`stopped`/`auto_resume_*`）和 `status`/`control_version`；`events(waiting)` 含 `waiting_reason`；`events(round_*)` 含 `reason`/`error_code`。但 `problems` 行本身不保存“为什么变成当前状态”的字段；`pause`/`stop` 没有原因字段；`finish` 的 `note` 存在 `completion_json`；`waiting_json` 只覆盖 `waiting_user`。控制动作与自动状态变化通过 `action` 名称区分（如 `auto_resume_message` vs `resume`），但没有统一的 `state_change_reason` 表。

### 4.3 Knowledge 现状（重点）

#### 4.3.1 当前知识数据模型

`knowledge_items`（`src/store.rs:200-214`）+ `knowledge_evidence`（`src/store.rs:216-224`）；API/上下文视图 `KnowledgeItemView`（`src/types.rs:999-1020`）；输入 `KnowledgeInput`（`src/types.rs:1024-1032`）；更新操作 `StateUpdates`（`src/types.rs:1045-1056`）；`PlanOutput.state_updates`（`src/types.rs:1064-1074`）。

**属性存在性检查**：

| 属性 | 是否存在 | 实际位置/语义 | 证据 |
| --- | --- | --- | --- |
| `id` | 是 | `knowledge_items.id`，`kn_...` | `src/store.rs:201`、`585` |
| `kind` | 是 | `fact` / `assumption` / `excluded` 字符串，无 CHECK 约束 | `src/store.rs:203`、`704-708`、`2109-2113` |
| `nature` | **否** | 无；`kind` 承担类似角色 | 全仓无匹配 |
| `status` | 是 | `active` / `superseded` / `retracted` | `src/store.rs:205`、`612-626`；`src/types.rs:1005` |
| `verification` | **否** | 无验证状态/记录 | 全仓无匹配 |
| `lifecycle` | **否**（无独立字段） | 由 `status` 兼任 | 全仓无匹配 |
| `confidence` | 是 | `high` / `medium` / `low`，默认 `medium`；仅 `state_updates` 校验，旧版/回填固定 `medium` | `src/store.rs:206`、`586-591`；`src/workflow/validate.rs:384-395` |
| `verify_by` | 是 | 自由文本提示（≤500 字），不是验证记录 | `src/store.rs:207`；`src/workflow/validate.rs:396-409` |
| `verified_by` | **否** | 无 | 全仓无匹配 |
| `verified_at` | **否** | 无 | 全仓无匹配 |
| `evidence_refs` | 是（规范化到子表） | `knowledge_evidence` 行；`KnowledgeItemView.evidence_refs` | `src/store.rs:216-224`、`628-684`；`src/types.rs:1011` |
| `supersedes` | 是 | 仅显式 `supersede` 时写入新条目的 `supersedes=old_id`；旧版同步不写 | `src/store.rs:210`、`593-606`；`src/engine/rounds.rs:2096-2105` |
| `created_round` | 是 | 创建轮次；回填为 0 | `src/store.rs:208`、`593-594`、`941-943` |
| `updated_round` | 是 | 状态变更轮次；证据合并时不更新 | `src/store.rs:209`、`620-624` |
| `run_id` | **否** | 无；仅 `conclusions.run_id` / `decision_runs.id` | `src/store.rs:200-214` |
| `project_revision` | **否** | 无 | 全仓无匹配 |
| `material_versions` | **否**（条目级无） | 仅 `knowledge_evidence.material_version_id`（且仅 `material:` 引用时写入） | `src/store.rs:220`、`531` |

#### 4.3.2 逐项回答

1. **`fact`、`assumption`、`excluded` 的真实语义。**
   - 三者只是 `kind` 字符串，没有枚举约束或独立语义校验（`src/store.rs:203`、`704-708`、`2109-2113`）。
   - `fact`：模型声明的“事实”。在 `state_updates.add_facts` 中校验要求至少一个 `evidence_refs`（`src/workflow/validate.rs:379-383`），但该要求只是语法检查：无效/不属于当前题目的引用会在写入时被静默丢弃（`src/store.rs:526-530`），因此仍可能落库为无证据事实。旧版路径的 `facts` 没有逐条证据，只有本轮 `report:/message:/task:/candidate:` 级引用（`src/engine/rounds.rs:1895-1900`、`2143-2159`）。
   - `assumption`：模型声明的未验证假设；`verify_by` 是自由文本提示（如“检查编码”），没有验证流程或验证结果字段（`src/workflow/validate.rs:396-409`；`tests/state_passing.rs:50-55`）。
   - `excluded`：模型声明的已排除项；无证据强制要求（`src/workflow/validate.rs:462`）。
   - 结论：`fact` 不是“人工确认的真理”，而是“模型声明为事实且（结构化路径下）带证据引用”的条目；没有独立 verification 状态。

2. **是否存在知识条目的独立版本？**
   **不存在。** `knowledge_items` 没有 `revision`/`version` 字段，没有 `knowledge_revisions` 表。条目文本不可更新；状态变更原地覆盖 `status`/`updated_round`/`updated_at`；`supersede` 创建新行并用 `supersedes` 指向旧行；`retract` 只改旧行状态。无法查询“某条目在第 N 版时的完整内容/状态”。

3. **`active`、`superseded`、`retracted` 的准确含义。**
   - `active`：当前有效条目；`load_knowledge_items_conn` 返回所有状态，`bounded_knowledge_items` 只把 `active` 送入决策上下文（`src/engine/rounds.rs:1467`）。
   - `superseded`：被替换/被旧版同步判定为不再当前。来源有两种：
     - 显式 `state_updates.supersede`：旧条目 `active -> superseded`，新条目 `supersedes=old`（`src/engine/rounds.rs:2079-2108`）。
     - 旧版同步 `sync_knowledge_from_lists_tx`：本轮列表未包含的 active 条目被标为 `superseded`，不写 `supersedes`（`src/store.rs:742-746`）。
   - `retracted`：仅由 `state_updates.retract` 触发，`active -> retracted`（`src/engine/rounds.rs:2069-2078`）；无原因/操作者；`update_knowledge_status_tx` 只更新 `status='active'` 的行（`src/store.rs:620-624`），所以已 `superseded` 的条目不能再被 `retract`，已 `retracted` 的条目不能恢复为 `active`。

4. **知识核验与知识有效性是否分离？**
   **没有分离。** 没有 `verification`/`verified_by`/`verified_at`；`verify_by` 只是模型填写的提示文本；`status` 同时承担“是否当前有效”和“是否被替换/撤回”；`confidence` 是模型自评。人工只能确认/排除候选（`candidates`），不能核验知识条目（无对应 API）。

5. **知识条目的新增、修改、撤销、替代语义。**
   - 新增：`insert_knowledge_item_tx`（`src/store.rs:549-610`）。若 `status='active'`，先按 `problem_id + kind + 规范化文本` 查找 active 条目；命中则只合并证据引用并返回已有 id（`563-583`）；否则插入新行。
   - 修改：没有原地修改 `text`/`kind`/`confidence`/`verify_by` 的路径；只能通过 `supersede` 新建条目。
   - 撤销：`state_updates.retract` 把 active 条目改为 `retracted`（`src/engine/rounds.rs:2069-2078`）；无人工撤销 API。
   - 替代：`state_updates.supersede` 把旧条目改为 `superseded`，再插入新条目并写 `supersedes=old`（`2079-2108`）；若旧 id 不存在或不是 active，静默忽略；若新文本命中另一个 active 条目，`insert_knowledge_item_tx` 返回已有 id，旧条目已被 superseded 但新条目不会写 `supersedes`（`2088-2105` + `577-583`）。
   - 旧版同步：`sync_knowledge_from_lists_tx` 对列表逐项插入/合并证据，然后把不在列表中的 active 条目标为 `superseded`（`src/store.rs:704-747`）；不写 `supersedes`，不处理 `retracted`。

6. **当前文本去重的具体判定依据。**
   `normalize_knowledge_text`：保留字母数字字符并转小写，丢弃标点/空白/其他字符（`src/store.rs:541-546`）。去重条件：同一 `problem_id`、同一 `kind`、`status='active'`，且 `current == text` 或 `normalize_knowledge_text(current) == normalized`（`src/store.rs:563-580`）。这是纯文本规范化匹配，不是语义去重；不同措辞、同义改写、不同语言表达都会成为新条目。旧版同步的“保留”判断却使用精确 `item.trim() == text`（`src/store.rs:743`），与插入时的规范化匹配不一致（见 §4.3.4）。

7. **不同材料版本的同名知识是否会被合并。**
   **会。** 去重键只有 `problem_id + kind + 规范化文本`，不包含材料版本或证据（`src/store.rs:563-580`）。同一文本从材料 v1 和 v2 分别提出时，会命中同一 active 条目，只追加 `knowledge_evidence`（可能同时带 v1/v2 的 `material_version_id`）。条目本身没有 `material_versions` 字段，`bounded_knowledge_items` 也不按材料版本过滤（`src/engine/rounds.rs:1457-1511`）。因此旧材料版本得出的知识会与新材料版本的知识混在同一个 active 条目中，无法区分“这条知识适用于哪个材料版本”。

8. **人工确认后是否仍可能被其他写入口覆盖。**
   **会。** 当前没有“人工确认知识”的入口；人工只能确认/排除候选（`candidates`），候选确认不会写入 `knowledge_items`。知识条目的唯一写入口是模型计划提交（`commit_round_tx`）和启动回填。下一轮模型可以通过 `retract`/`supersede` 修改任何 active 条目，旧版路径还可以因模型未重复该条目而将其标为 `superseded`。没有 `locked`/`verified` 保护位。

9. **历史知识是否能够完整恢复。**
   **不能完整恢复。**
   - 旧条目行保留 `text` 和最终 `status`，但没有状态变更历史（何时从 active 变 superseded/retracted、由谁、为什么）。
   - `supersedes` 只提供显式替代链的单向指针；旧版同步的 superseded 条目没有指针。
   - `decision_runs.plan_json` 保存每轮模型计划，`conclusions.facts_json` 保存当时 `state_json` 的事实快照（`src/engine/rounds.rs:2225-2240`），可用于部分重建，但不是知识表快照。
   - 没有按轮次/版本恢复知识状态的 API；`restore_snapshot` 只恢复任务工作区文件，不恢复知识/工程状态（`src/engine/actions.rs:2468-2678`）。
   - 回填条目没有证据引用和真实创建轮次（`created_round=0`）。

10. **是否存在没有来源的知识条目。**
    **存在，且有多条路径：**
    - `backfill_knowledge_items` 从 `state_json` 回填的条目没有 `knowledge_evidence`（`src/store.rs:939-944`）。
    - 旧版路径中，若本轮 `report_ids`/`message_ids` 为空（例如仅 `retry_granted` 触发的轮次），`evidence` 为空，`sync_knowledge_from_lists_tx` 插入的条目没有证据引用（`src/engine/rounds.rs:1895-1900`、`2143-2159`；`src/store.rs:734-740`）。
    - `state_updates.add_assumptions` / `add_excluded` 不要求 `evidence_refs`（`src/workflow/validate.rs:460-462`），可为空。
    - `state_updates.add_facts` 虽然校验要求非空，但无效引用会被 `add_knowledge_evidence_tx` 静默跳过（`src/store.rs:526-530`），最终可能零证据。
    - `supersede.new` 不要求证据（`src/workflow/validate.rs:510-514`）。
    - `source:` / `probe:` / `ref:` 引用不校验目标存在性（`src/store.rs:509-510`），属于自由来源标签。

11. **旧数据迁移如何保留原有生命周期。**
    `backfill_knowledge_items` 只读取 `state_json` 的三个字符串数组，全部插入为 `status='active'`、`confidence='medium'`、`created_round=0`、`updated_round=0`、`created_at=problems.created_at`、`updated_at=problems.created_at`（`src/store.rs:929-945`）。旧格式没有生命周期信息，因此无法保留 `superseded`/`retracted`；所有旧条目都被视为 active。若某题目已有任意 `knowledge_items`（count > 0），整个题目跳过回填（`src/store.rs:919-926`），旧 `state_json` 中未迁移的条目不会补入。

12. **当前是否具备迁移幂等性。**
    - 重复启动：对已回填题目（count > 0）跳过，不会重复插入；`migrate_problem_columns` 按列存在性检查，幂等；`backfill_report_digests` 用 `NOT EXISTS` + `INSERT OR REPLACE`，幂等。
    - **但不是崩溃原子**：`backfill_knowledge_items` 在 `Store::open` 中直接逐条 `INSERT`，没有显式事务（`src/store.rs:961-964`、`939-945`）。若进程在某个题目插入部分条目后崩溃，下次启动看到 count > 0 就跳过，剩余条目永久缺失。`backfill_report_digests` 按报告逐条处理，崩溃后未处理的报告仍会被 `NOT EXISTS` 选中，恢复性更好。
    - 没有 schema 版本号，无法判断“迁移进行到哪一步”。

#### 4.3.3 旧版字段与新版结构化知识的兼容逻辑

`commit_round_tx` 的合并逻辑（`src/engine/rounds.rs:2064-2196`）：

1. 读取 `problems.state_json` 为 `old_state: FactState`（`2067`）。
2. 若 `plan.state_updates` 为 `Some(updates)`：
   - 先执行 `retract`：对每个 id 调用 `update_knowledge_status_tx(..., "retracted", ...)`，返回值被忽略（`2069-2078`）。
   - 再执行 `supersede`：查询旧条目 `kind` 且 `status='active'`；若存在，先标旧条目 `superseded`，再插入新条目（`supersedes=old`）（`2079-2108`）。
   - 再执行 `add_facts`/`add_assumptions`/`add_excluded`：逐项 `insert_knowledge_item_tx(..., "active", ...)`（`2109-2126`）。
   - 对每个 kind，若对应的 `add_*` 非空，则跳过该 kind 的旧版列表；否则把旧版 `plan.facts/assumptions/excluded` 逐项包装成 `KnowledgeInput`（带本轮 `evidence`）插入（`2127-2161`）。
   - 最后 `load_knowledge_items_tx`，取所有 `status='active'` 条目，按 `kind` 生成 `facts`（最多 300 条、精确文本去重）、`assumptions`、`excluded`（精确文本去重），作为新的 `state_json`（`2162-2180`）。
3. 若 `plan.state_updates` 为 `None`（旧版路径）：
   - `facts = merge_unique(old_state.facts, plan.facts, 300)`（旧事实优先保留，超过 300 截断）。
   - `assumptions = dedup_preserve(plan.assumptions)`（**完全替换**旧 assumptions，不保留旧值）。
   - `excluded = merge_unique(old_state.excluded, plan.excluded, 300)`。
   - 调用 `sync_knowledge_from_lists_tx(facts, assumptions, excluded, evidence, round)` 镜像到知识表（`2181-2196`）。
4. 最后把新 `FactState` 写回 `problems.state_json`（`2258-2284`）。

**兼容性要点**：
- `PlanOutput` 的旧字段仍必填（`src/types.rs:1064-1074`）；系统提示要求使用 `state_updates` 时旧字段可为空数组或简短摘要（`src/workflow/llm.rs:101`）。
- `DecisionContext` 同时包含 `state`（来自 `state_json`，经 `bounded_state_list` 截断）和 `knowledge`（来自 `knowledge_items`，仅 active，经 `bounded_knowledge_items` 截断）（`src/engine/rounds.rs:1629-1639`）。
- `ProblemState` 同时包含 `state` 和 `knowledge`（`src/store.rs:1806-1826`）。
- 旧版同步给条目附带的证据是“本轮输入级”而非“逐条事实级”（`docs/ACCEPTANCE.md:790`）。

#### 4.3.4 可能导致重复、丢失、错误覆盖及撤销记录复活的情况

| 类型 | 场景 | 代码依据 | 后果 |
| --- | --- | --- | --- |
| 重复 | 语义相同但措辞不同的知识 | `normalize_knowledge_text` 只做字符规范化（`src/store.rs:541-546`、`563-580`） | 产生多条 active 条目；上下文预算被占用 |
| 重复 | 旧版同步“规范化匹配但非精确匹配”导致条目被 superseded 后下一轮重新插入 | `src/store.rs:727-733` 用规范化匹配并 `continue`；`742-746` 用精确匹配判断是否 supersede | 同一文本出现“旧条目 superseded + 新条目 active”的重复历史；`state_json` 与 `knowledge_items` 可能不一致 |
| 丢失 | 旧版路径 `assumptions` 完全替换 | `src/engine/rounds.rs:2183` `dedup_preserve(&plan.assumptions)`；`src/store.rs:742-746` | 模型未重复的旧假设全部变 superseded；若模型只是省略，知识丢失 |
| 丢失 | 旧版 `facts`/`excluded` 上限 300 且旧值优先 | `src/engine/rounds.rs:2182`、`2184`；`merge_unique` `2669-2684` | 旧事实占满 300 后，新事实被丢弃；`state_json` 与知识表可能不一致 |
| 丢失 | 旧版同步对超过 300 的 active 知识做“不在列表即 superseded” | `src/engine/rounds.rs:2162-2180`（state_json 只取前 300）→ 下一轮旧版 `sync` `src/store.rs:742-746` | 第 301 条之后的 active facts 被 superseded |
| 丢失 | `retract`/`supersede` 的 id 不存在或非 active 被静默忽略 | `src/engine/rounds.rs:2069-2078`、`2080-2087` | 模型以为已撤销/替换，实际未生效，且无错误反馈 |
| 丢失 | `add_facts` 的 `evidence_refs` 全部无效被静默丢弃 | `src/store.rs:526-530` | 事实落库但无证据；无法追溯 |
| 丢失 | 回填非事务、部分失败后 count>0 跳过 | `src/store.rs:903-950`、`961-964` | 部分旧知识永久未迁移 |
| 错误覆盖 | 旧版路径以 `state_json` 旧值为基线，结构化路径以 `knowledge_items` 为基线，混合使用 | `src/engine/rounds.rs:2067`、`2162-2196` | 两条路径对“当前知识”的定义不同；可能把已 retract 的文本从旧 `state_json` 重新带入（若旧 `state_json` 尚未更新/被手工修改） |
| 错误覆盖 | `supersede` 新文本命中另一个 active 条目 | `src/engine/rounds.rs:2088-2105` + `src/store.rs:577-583` | 旧条目已 superseded，但新条目未建立 `supersedes` 链接，替代链断裂 |
| 错误覆盖 | 旧版同步不写 `supersedes` | `src/store.rs:742-746` | 无法追溯被谁替代；历史链缺失 |
| 撤销复活 | `retracted` 文本再次被 add（任意路径） | `src/store.rs:563` 只查 `status='active'`；`585-609` 插入新 id | 同一文本以新 id 复活为 active；旧 retracted 行仍在，但无关联；无唯一约束阻止 |
| 撤销复活 | `superseded` 文本再次被 add | 同上 | 同一文本重新 active，旧 superseded 行无关联 |
| 撤销复活 | 旧版同步把 retracted 文本当作新条目插入 | `src/store.rs:704-746` 只查 active | 模型在旧版 `facts` 中重复已撤回内容即可复活 |
| 证据不更新 | 去重命中后只追加证据，不更新 `updated_at`/`updated_round` | `src/store.rs:577-583`、`519-539` | 条目时间戳不能反映证据变化；审计困难 |
| 材料版本混淆 | 同一文本跨材料版本合并 | `src/store.rs:563-580`；无 `material_versions` 字段 | 旧版本知识被当作当前版本知识使用；`stale_material` 只用于候选，不用于知识 |

---

## 5. History 现状

### 5.1 可用于历史追溯的数据来源

| 来源 | 表/文件 | 内容 | 证据 |
| --- | --- | --- | --- |
| 事件流 | `events` | 状态/控制/任务/报告/候选/结论/轮次等事件，按题目 `seq` 递增 | `src/store.rs:288-296`、`1024-1072` |
| 决策轮次 | `decision_runs` | 每轮输入快照、计划 JSON、状态、错误、用量、时间 | `src/store.rs:226-246`；`src/engine/rounds.rs:593-660`、`1784-2320` |
| 消息 | `messages` | 人类追问/目标更新原文、处理轮次、复用结论 | `src/store.rs:169-183` |
| 结论 | `conclusions` | 每轮结论、当时 facts、证据、请求文本、上下文摘要、复用来源 | `src/store.rs:185-198` |
| 报告 | `reports` | 每次尝试的结果、已知/未知/卡点/候选/错误、快照/日志引用 | `src/store.rs:137-158` |
| 报告摘要 | `report_digests` | 报告的结构化摘要 | `src/store.rs:160-167` |
| 任务/尝试 | `tasks`、`task_attempts` | 任务定义、状态、每次尝试的工作区/日志/快照/材料版本 | `src/store.rs:94-135` |
| 快照 | `snapshots` + 磁盘 | 工作区文件、清单、材料版本、哈希 | `src/store.rs:273-286`；`src/snapshots/mod.rs` |
| 候选 | `candidates` + `candidate_events` | 候选值、来源、人工状态、检测事件台账 | `src/store.rs:248-271` |
| 知识 | `knowledge_items` + `knowledge_evidence` | 条目文本、最终状态、轮次、证据引用 | `src/store.rs:200-224` |
| 指纹 | `fingerprints` | 匹配结果、后端、候选、错误 | `src/store.rs:78-92` |
| 材料 | `materials` | 版本、哈希、探测结果、分享策略 | `src/store.rs:52-69` |
| 文件 | blobs、attempt 日志、快照文件 | 原始内容/执行日志/工作区副本 | `src/store.rs:2415-2417`；`src/executor/prepare.rs`；`src/snapshots/mod.rs` |

### 5.2 逐项回答

1. **哪些记录只追加。**
   - `events`（除 `event_retention` 裁剪）、`messages`（内容不可改，仅 `processed_round` 可更新）、`conclusions`、`candidate_events`、`material_uploads`、`idempotency_requests`、`fingerprints`、`knowledge_evidence`（`INSERT OR IGNORE`，除级联）、`snapshots` 文件与清单、`blobs`、`materials`（除 `share_allowed` 升级）。
   - `report_digests` 是 `INSERT OR REPLACE`，但每个报告只生成一次（finalize 或回填），内容由不可变的报告字段派生。
2. **哪些记录允许覆盖。**
   - `problems`（大量字段）、`tasks`（状态/当前尝试/计数/抑制）、`task_attempts`（状态/错误/时间/引用/材料版本/取消标记）、`reports`（`processed_round`/`processed_run_id`/`observer_processed`）、`decision_runs`（状态/计划/错误/用量/完成时间）、`candidates`（状态/决定时间/备注/来源）、`knowledge_items`（`status`/`updated_round`/`updated_at`）、`snapshots`（`status`）、`materials.share_allowed`、`problems.state_json`。
3. **哪些记录会自动清理。**
   - `events`：`event_retention` 配置时按题目删除旧事件（`src/store.rs:1048-1060`）。
   - 快照目录：启动 `reconcile_startup` 清理临时目录、孤儿目录，并把无效快照索引标为 `invalid`（`src/engine/mod.rs:600-623`；`src/snapshots/mod.rs:1244-1360`）。
   - 上传临时文件：请求失败/完成时清理（`src/http.rs` 的 `TmpFileCleanup`；`docs/ACCEPTANCE.md:519`）。
   - 没有清理：`reports`、`messages`、`conclusions`、`decision_runs`、`task_attempts`、`snapshots` 索引行、blobs、attempt 工作区/日志、`knowledge_items`、`candidates`。
4. **`event_retention` 的实际影响。**
   - 配置来源：`BATON_EVENT_RETENTION` 环境变量（`src/config.rs:758`、`887-888`）；`0` 表示 `None`（不裁剪）；默认 `None`（`src/config.rs:559`）。
   - 行为：`append_event_tx` 在追加新事件后，若 `Some(limit)`，计算 `new_min = seq.saturating_sub(limit) + 1`，删除 `seq < new_min` 的事件，并更新 `problems.min_event_seq`（`src/store.rs:1048-1064`）。
   - 读取：`list_events` 在 `after + 1 < min_event_seq` 或 `after > last_event_seq` 时返回 `410 history_expired`，并带 `last_seq`/`min_seq`（`src/store.rs:1074-1105`；`src/http.rs:648-666`）。
   - 影响：事件流只保留最近 N 条；SSE 断线过久会触发历史过期，前端需重新读取状态（`docs/ACCEPTANCE.md` / `tests/ec16_18_lifecycle.rs`）。业务表不受影响，但依赖事件的审计/状态变化历史会缺失。
5. **删除普通事件后还能否追溯历史变化。**
   部分可以：
   - 仍保留：`problems` 当前值、`decision_runs`（每轮计划/状态/用量）、`conclusions`（每轮结论/事实快照）、`messages`（人类输入/目标更新）、`reports`/`task_attempts`/`snapshots`（执行历史）、`knowledge_items`（当前条目与最终状态）、`candidates`（当前状态/来源）。
   - 丢失：事件序号窗口之前的控制动作（pause/resume/stop/restart/finish）、等待原因事件、目标更新事件、任务创建/重试/抑制事件、候选检测/确认事件、结论事件、轮次开始/提交/丢弃事件。`min_event_seq` 只表示“已裁剪”，不提供被删内容。
   - 知识状态变化本来就不写事件，因此无论是否裁剪都无法从事件追溯。
6. **是否保存修改前和修改后的内容。**
   大多数修改只保存“当前值”，不保存前后对照：
   - `target`：新值在 `messages(kind=target_update)`；旧值不保存（初始 target 不在 messages）；`events(target_updated)` 只有新 `target_revision`。
   - `status`/`control_version`：`control_changed` 事件只有新状态/新版本/动作，没有旧状态/旧版本。
   - `budget_json`：`control_changed` 只有 `budget_adjusted` 布尔，没有旧/新额度。
   - `knowledge_items.status`：原地覆盖，无旧状态记录；`text` 不可改，旧文本仍在行内；`supersedes` 只在新行记录旧 id。
   - `candidates.status`：原地覆盖；`events(candidate_confirmed/excluded)` 只含新状态/备注/材料版本，不含旧状态（但旧状态通常可由事件序列推断，若事件未裁剪）。
   - `reports`/`messages`/`conclusions`：内容不可变，天然保留。
   - `decision_runs.plan_json`：保存模型计划（提交/失败/丢弃时），是较完整的“决策前输出”记录。
   - `task_attempts`：每次尝试独立行，保留旧尝试；`tasks.current_attempt_id` 指向最新。
   - `snapshots`：保留工作区文件副本；`restore_snapshot` 生成新 attempt，不覆盖旧快照/旧 attempt（`src/engine/actions.rs:2587-2623`）。
7. **是否记录操作人、时间、修改原因。**
   - 时间：多数表有 `created_at`/`updated_at`/`started_at`/`finished_at`/`decided_at`/`first_seen_at`；`reports`/`messages`/`conclusions`/`events`/`knowledge_evidence`/`fingerprints`/`candidate_events`/`snapshots` 只有 `created_at`。
   - 操作人：**所有表都没有 `actor`/`operator`/`created_by`/`updated_by` 字段**。`messages.role` 固定 `'user'`；事件 payload 没有操作者；无法区分 Human、Engine、Observer、Model 的写入。
   - 原因：部分事件有 `reason`/`error_code`/`waiting_reason`/`note`（如 `task_suppressed.reason`、`task_retried.reason`、`round_discarded.reason`、`candidate_*` 的 `note`、`problem_finished.note`）；知识 `retract`/`supersede`、目标更新、暂停/停止、预算调整没有原因字段。
8. **是否能够恢复指定历史版本的工程定义及知识状态。**
   **不能。**
   - 没有 `project_revisions`/`knowledge_revisions`；`problems` 行只有当前值；`knowledge_items` 只有当前行 + 最终状态。
   - `restore_snapshot` 只恢复任务工作区文件到新 attempt，不恢复 `problems`/`knowledge_items`/`state_json`（`src/engine/actions.rs:2468-2678`）。
   - 可以部分重建：`decision_runs.plan_json` + `conclusions.facts_json` + `messages` + `events`（若未裁剪）+ `reports`/`snapshots`；但需要重放/人工推断，不是系统能力。
9. **是否存在重复或相互矛盾的历史来源。**
   存在多组可能不一致的来源：
   - `events` vs 业务表当前值（事件可能被裁剪；业务表可能被后续修改）。
   - `decision_runs.plan_json` vs `conclusions` vs `knowledge_items` vs `state_json`（计划、结论、规范化知识、兼容摘要四者可能不同）。
   - `messages(kind=target_update)` vs `problems.target`（当前值只保留最新；历史消息保留每次更新文本，但初始 target 不在 messages）。
   - `reports` vs `report_digests`（通常一致；手工改库/旧数据回填可能不同）。
   - `candidates.sources_json` vs 报告/日志（检测时快照 vs 当前文件）。
   - `tasks.status` vs `latest_report`（late 报告不更新任务状态；`build_task_views` 取最新非 late 报告）。
   - `problems.waiting_json` vs `status`（`waiting_reason` 无条件暴露，见 §3.1 第 7 条）。
   没有统一对账/修复任务；`reconcile_startup` 只对账快照。
10. **审计记录与业务状态是否在同一事务内提交。**
   大多数是：`append_event_tx` 接收 `&Transaction`，在 `with_tx` 闭包内与业务 SQL 一起提交（`src/store.rs:1024-1072`；`src/engine/actions.rs`、`rounds.rs`、`mod.rs`、`store.rs` 的 finalize/recovery 均如此）。
   例外/缺口：
   - `Store::open` 的建表/迁移/回填不在显式事务内，也不写事件（`src/store.rs:961-964`）。
   - `set_snapshot_status` 不写事件（`src/store.rs:1542-1553`）。
   - `mark_observer_processed` 不写事件（`src/store.rs:2172-2187`）。
   - `set_attempt_material_versions` 不写事件（`src/store.rs:2594-2609`）。
   - `add_fingerprint`/`add_report_fingerprint_if_absent` 不写事件（`src/store.rs:1423-1483`）。
   - `record_usage` 不写事件（`src/store.rs:1487-1504`）。
   - 知识条目新增/状态变化不写事件（`src/engine/rounds.rs:2064-2196` 只写 `round_committed`）。
   - `create_problem` 的 blob 写入在 DB 事务之前；`ensure_initial_fingerprints` 在 DB 事务之后单独执行（`src/engine/actions.rs:898-915`）。
   - `upload_materials` 的 blob 写入在 `add_materials` 事务之前；`ensure_initial_fingerprints`/`apply_material_effects` 在之后单独事务（`src/engine/actions.rs:955-968`）。
   - `restore_snapshot` 的文件恢复在 DB 事务闭包内执行（同步 FS），事件与 DB 同事务；但 FS 操作不受 DB 回滚保护（`src/engine/actions.rs:2579-2674`）。

---

## 6. Evidence 现状

### 6.1 全部证据及引用类型

| 类型 | 载体 | 字段/结构 | 证据 |
| --- | --- | --- | --- |
| 知识证据引用 | `knowledge_evidence` + `KnowledgeEvidenceRef` | `kind`（`report`/`task`/`fingerprint`/`material`/`message`/`candidate`/`conclusion`/`source`/`probe`/`run`/`ref`）、`id`、`material_version_id` | `src/store.rs:216-224`、`467-492`；`src/types.rs:988-994` |
| 结论证据 | `conclusions.evidence_json` | 字符串数组（如 `report:<id>`、`message:<id>`、`task:<id>`、`candidate:<id>`） | `src/store.rs:192`；`src/engine/rounds.rs:1895-1900`、`2198-2212`；`src/engine/actions.rs:2079-2085` |
| 报告候选发现 | `reports.candidates_json` | `CandidateFinding { value, location, excerpt }` | `src/store.rs:147`；`src/types.rs:792-799` |
| 候选来源 | `candidates.sources_json` | `CandidateSource { task_id, attempt_id, report_id, log_path, line, excerpt, source_kind }` | `src/store.rs:256`；`src/types.rs:823-839` |
| 完成证据 | `problems.completion_json.evidence` | 字符串数组（自由文本 + `candidate:<id>`） | `src/types.rs:1327-1335`；`src/engine/actions.rs:2077-2099` |
| 指纹候选来源 | `fingerprints.candidates_json` | `FingerprintCandidate { kb_id, title, score, source, excerpt, material_version_id, matched_fields }` | `src/types.rs:337-348`；`src/store.rs:87` |
| 报告摘要 | `report_digests.digest_json` | `ReportDigest { report_id, problem_id, task_id, attempt_id, status, summary, key_findings, unknown, blockers, error, snapshot_id, log_path, created_at }` | `src/types.rs:1375-1396`；`src/store.rs:752-786` |
| 快照清单 | `SnapshotManifest.files` | `SnapshotFileView { path, sha256, size }` + `material_versions` + `format_version` | `src/types.rs:1980-1997`；`src/snapshots/mod.rs:330-415` |
| 任务日志/工作区 | `task_attempts.log_path`/`workspace_path` | 文件路径 | `src/store.rs:121-122`；`src/executor/prepare.rs` |
| 材料探测 | `materials.probe_json` | `ProbeResult`（text/elf/archive/pdf/image/interaction 等） | `src/types.rs:285-310`；`src/store.rs:64` |
| 模型 Probe 分析 | 任务报告 `known` 文本 | `ProbeAnalysis` 摘要/观察/指纹文本/查询（不单独落表） | `src/probe/model.rs`；`src/executor/tasks.rs:2232-2285` |
| 来源聚合 | 读取时派生 `SourceReference` | 从指纹候选和报告文本提取 URL/来源 | `src/store.rs:4602-4750`；`src/types.rs:1698-1718` |
| 冲突 | 读取时派生 `ConflictView` | 从非 late completed 报告 `known` 的 `key: value` 提取 | `src/store.rs:4490-4539`；`src/types.rs:1675-1681` |

### 6.2 按类别分类

| 类别 | 现有对象 | 说明 |
| --- | --- | --- |
| **raw（原始记录）** | `materials` 元数据 + `blobs` 原始内容、`reports` 原始字段、`messages` 原文、`task_attempts` 日志/工作区、`snapshots` 文件与清单、`candidates` 检测值、`events` 原始 payload | 直接来自用户/执行/文件；部分为不可变 |
| **observation（观察记录）** | `reports.known/unknown/blockers`、`report_digests`、`fingerprints` 候选、`ProbeAnalysis` 观察、`candidates` 检测结果、`sources` 聚合 | 由执行/探测/观察模块产生；部分为派生 |
| **derived（派生信息）** | `report_digests`、`fingerprints`、`candidates.sources_json`、`problems.state_json`、`problems.usage_json`/计数、`build_missing_groups`/`build_conflict_views`/`build_source_references`、`conclusions.facts_json` | 从原始数据计算/汇总；部分落库、部分读取时计算 |
| **judgment（判断结果）** | `candidates.status`（confirmed/excluded）+ `decision_note`、`problems.outcome`/`completion_json`、`knowledge_items`（fact/assumption/excluded + confidence）、`conclusions.content`、`decision_runs.plan_json` | 人工或模型判断；知识条目是模型判断，候选状态是人工判断 |

### 6.3 逐项回答

1. **当前 `EvidenceRef` 的完整定义。**
   代码中没有名为 `EvidenceRef` 的类型；对应类型是 `KnowledgeEvidenceRef`（`src/types.rs:988-994`）：
   ```
   kind: String   // report | task | fingerprint | material | message | candidate | conclusion | source | probe | run | ref
   id: String
   material_version_id: Option<String>
   ```
   写入时由 `parse_evidence_ref` 解析字符串（`src/store.rs:467-492`）：识别 `kind:id`，未知前缀整体归为 `kind="ref"`、`id=原字符串`；`add_knowledge_evidence_tx` 对 `material` 引用设置 `material_version_id=id`（`src/store.rs:531`）。其他证据载体（`conclusions.evidence_json`、`completion_json.evidence`、`CandidateSource`、`CandidateFinding`、`ReportDigest`、`SnapshotManifest`）没有统一的 `EvidenceRef` 类型。
2. **引用身份是否具有唯一性。**
   - `knowledge_evidence` 以 `(knowledge_id, evidence_kind, evidence_id)` 为主键，保证同一知识条目对同一引用的唯一性；同一引用可被多个知识条目引用。
   - 没有全局证据 ID；引用身份是 `(kind, id)` 字符串对（`material` 额外有 `material_version_id`）。
   - `candidate_events` 以 `(problem_id, event_id)` 唯一；`candidates` 以 `(problem_id, candidate_key)` 唯一；`snapshots`/`reports`/`tasks`/`materials` 等以各自 id 唯一。
3. **引用是否固定具体版本。**
   - `material` 引用：`id` 是 `materials.id`（每个版本一行），并写 `material_version_id=id`，因此固定到具体材料版本（`src/store.rs:531`）。
   - `report`/`task`/`fingerprint`/`message`/`candidate`/`conclusion`/`run`：引用行 id，但目标行可能被更新（如 `candidates.status`、`decision_runs.status`、`tasks.status`），不是不可变版本；不过这些行的核心内容（报告、消息、结论）通常不可变。
   - `source`/`probe`/`ref`：自由字符串，不固定版本、不校验存在性（`src/store.rs:509-510`）。
   - `snapshots`：快照 id 固定文件集；索引 `status` 可变（`ready`/`invalid`），但文件内容不可变。
   - 知识条目本身没有 `material_versions` 字段，只有证据引用上的 `material_version_id`；条目可混合多个材料版本的证据（见 §4.3.2 第 7 条）。
4. **是否能够区分引用来源和证据支持关系。**
   部分区分：
   - `knowledge_evidence` 表示“知识条目 ← 来源引用”的支持关系；`kind` 区分来源类型。
   - `conclusions.evidence_json` 是“本轮结论的证据字符串列表”，不区分每条事实与具体证据的对应关系（旧版路径是轮次级引用，`docs/ACCEPTANCE.md:790`）。
   - `CandidateSource.source_kind` 区分检测来源（如 `report`/`log`/`event`，`src/observer/mod.rs:575-587`）；`CandidateSource` 同时含 `task_id`/`attempt_id`/`report_id`/`log_path`/`line`/`excerpt`。
   - `SourceReference`/`SourceOrigin` 区分来源种类（fingerprint/search/dialogue/report/probe）与引用对象（`src/types.rs:1683-1718`）。
   - 没有“引用来源（provenance）”与“证据支持（support）”的独立关系表；`knowledge_evidence` 同时承担两者。
5. **引用对象被删除后的处理方式。**
   - 没有删除题目/材料/任务/报告/知识条目的 API；正常运行时引用对象不会被删除。
   - `problems` 删除会级联删除 `materials`/`tasks`/`reports`/`messages`/`conclusions`/`knowledge_items`/`knowledge_evidence`/`decision_runs`/`candidates`/`snapshots`/`events` 等（`ON DELETE CASCADE`）；但 `blobs`/快照文件/attempt 工作区不会被清理。
   - `events` 裁剪不涉及其他表引用（知识证据不引用事件）。
   - `knowledge_evidence` 没有指向目标表的外键；若目标行被直接 SQL 删除，引用会悬空，读取时不会校验。
6. **是否存在悬空引用。**
   - 正常 API 路径：核心类型引用在写入时校验 `SELECT 1 FROM <table> WHERE id=? AND problem_id=?`（`src/store.rs:494-517`），无效则跳过；因此不会写入指向不存在核心行的引用。
   - `source`/`probe`/`ref` 不校验，天然可能是“悬空/自由标签”。
   - `knowledge_evidence` 无目标外键；若通过 DB 直接删除目标行，会产生悬空引用。
   - `task_attempts.report_id`/`snapshot_id`、`tasks.current_attempt_id`、`reports.snapshot_id`、`decision_runs.report_ids_json`、`candidates.sources_json` 中的 id 均无外键；正常路径不删除目标，但直接 DB 操作可造成悬空。
   - `reports.snapshot_id` 可指向 `status='invalid'` 的快照（不是删除，但不可恢复）；`read_evidence` 会拒绝不可恢复快照（`src/executor/tasks.rs:3262-3264`）。
7. **是否存在跨工程错误引用。**
   - `knowledge_evidence`：核心表校验带 `problem_id`（`src/store.rs:512`），跨题引用被跳过；`source`/`probe`/`ref` 不校验。
   - `candidate_events`：`validate_candidate_event_refs` 校验 `task_id`/`report_id`/`material_version_ids` 属于当前题目（`src/store.rs:2193-2255`）；**不校验 `attempt_id`**（`src/observer/mod.rs:188-190` 注释明确说明）。
   - 快照：`get_snapshot` 按 `problem_id + snapshot_id` 查询（`src/store.rs:1513-1520`）；`restore_snapshot` 和 `read_evidence(snapshot_file)` 都按题目作用域拒绝跨题（`src/engine/actions.rs:2489-2496`；`src/executor/tasks.rs:3255-3260`；`tests/state_passing.rs:300-354`）。
   - `fingerprints.material_id`/`task_id`/`attempt_id` 无外键、无写入时归属校验（`src/store.rs:1423-1483`）；内部调用通常传当前题目对象，但 `add_fingerprint` 本身不验证。
   - `task_attempts.problem_id` 无外键；`finalize_attempt_tx` 校验 attempt 属于 task/problem（`src/store.rs:3970-3977`）。
   - `reports.task_id`/`attempt_id` 无外键；`finalize_attempt_tx` 校验 task/attempt 归属；取消/恢复路径由内部构造。
8. **派生记录是否保留原始来源。**
   - `report_digests`：保留 `report_id`/`task_id`/`attempt_id`/`snapshot_id`/`log_path`（`src/types.rs:1376-1396`）。
   - `fingerprints`：保留 `material_id`/`task_id`/`attempt_id`/`backend`；候选含 `source` URL、`material_version_id`、`matched_fields`（`src/types.rs:337-348`）。
   - `candidates`：`sources_json` 保留 `task_id`/`attempt_id`/`report_id`/`log_path`/`line`/`excerpt`/`source_kind`；`material_versions_json` 保留材料版本（`src/types.rs:823-839`）。
   - `knowledge_items`：通过 `knowledge_evidence` 保留引用；但条目本身无 `run_id`/`project_revision`，旧版同步/回填可能无证据。
   - `problems.state_json`：**不保留来源**，只有字符串数组（`src/types.rs:1084-1091`）。
   - `conclusions`：保留 `run_id`/`round_no`/`facts_json`/`evidence_json`/`request_text`/`context_digest`（`src/store.rs:185-198`）。
   - `conflicts`/`sources`/`missing_materials`：读取时派生，不落库；`ConflictSide`/`SourceOrigin` 带 `report_id`/`task_id`/`ref_id`/`material_versions`（`src/types.rs:1661-1718`）。
   - `build_candidate_views` 的 `stale_material` 是读取时计算，不落库（`src/store.rs:3551-3607`）。
9. **历史记录是否继承原始信息的权限限制。**
   当前没有记录级权限/ACL 模型。所有状态通过本地 HTTP API/SSE 返回，任何能访问监听地址的调用者都能读取 `ProblemState`（含 `reports`/`messages`/`conclusions`/`knowledge`/`candidates`/`events`/日志路径/摘要）以及 `read_evidence` 任务输出。`private_markers`/`share_allowed` 只控制**外发到模型/外部服务**的脱敏（`src/privacy.rs`；`src/engine/rounds.rs:1513-1727`），不控制本地 API 读取。历史副本（`report_digests`、`conclusions`、`events`、`snapshots`）不继承任何原始记录的权限限制，因为原始记录本身也没有权限字段。
10. **摘要、历史副本、导出内容是否可能泄露受限信息。**
   - `report_digests` 在本地 DB 中保存原始报告的 `summary`/`key_findings`/`unknown`/`blockers`/`error`，**未脱敏**（`src/store.rs:752-786`）；`read_evidence(kind=report)` 输出时会经 `privacy::sanitize_text`（`src/executor/tasks.rs:3000-3022`、`3117-3200`），但 DB 副本本身含原始内容。
   - `events` payload 含候选值、摘录、备注、日志路径等（如 `candidate_detected`，`src/store.rs:2086-2102`），通过 `/api/problems/{id}/events` 和 SSE 返回；本地 API 无权限隔离。
   - `conclusions`/`messages`/`reports` 原文通过 `ProblemState` 返回；`DecisionContext` 外发前会脱敏（`src/engine/rounds.rs:1513-1727`），但本地 API 不脱敏。
   - `snapshots`/`blobs`/attempt 日志是原始文件，无加密/权限隔离；`snapshot_detail` 可列出文件清单（`src/engine/actions.rs:2680+`），`restore_snapshot`/`read_evidence` 按题目作用域校验，但同题目内无进一步限制。
   - 导出：`tools/export` 对工具配置做敏感值脱敏（`src/tools_api.rs`；`tests/tools_import.rs`）；`GET /api/config` 对 API Key 做掩码（`src/config_api.rs:1-4`、`1540+`）。没有“导出题目状态/知识/历史”的专用接口；若直接复制 `baton.db`/data_dir，会包含全部原始数据。
   - `scripts/state_ab.py` 只发送固定示例场景，不读取本地 DB；API Key 只从环境变量读取（`scripts/state_ab.py:1-25`）。

---

## 7. 权限与事务一致性

### 7.1 权限矩阵（按代码实际能力）

> 说明：当前没有认证/授权层（`src/http.rs:61-179` 无 auth middleware；`security_headers` 只加 CSP/安全响应头，`src/http.rs:182-197`）。下表中的 Human 与 API 实际等价；Model 不能直接写 DB；Store 是唯一 SQLite 写入者；Database 是文件级访问。

| 角色 | Read | Create | Update | Delete | Verify | Retract |
| --- | --- | --- | --- | --- | --- | --- |
| **Human**（WebUI/HTTP 调用者） | 全部题目状态、事件、快照、配置（密钥掩码）、工具列表 | 创建题目、上传材料、发消息、目标更新、控制动作、任务重试、快照恢复、候选决策、配置/工具 CRUD | 通过上述 API 间接修改题目/任务/候选/配置；不能直接改知识/事件/报告 | 无删除题目/材料/知识 API；可删除工具/SSH/MCP/模型方案/配置项 | 候选 confirm（`candidate_decision`）；不能核验知识 | 不能直接 retract 知识；只能通过模型计划间接 retract |
| **API** | 同 Human（无认证，本机 HTTP） | 同 Human | 同 Human | 同 Human | 同 Human | 同 Human |
| **Engine**（`engine/*`） | 全部 DB 表、文件、配置 | 创建轮次/任务/尝试/报告/结论/事件/知识/候选（经 Store） | 更新 `problems` 状态/版本/预算/用量、`tasks`/`task_attempts`/`reports`/`decision_runs`/`candidates`/`knowledge_items`/`snapshots` | 无业务删除；仅事件裁剪（`event_retention`） | 无知识核验；候选状态由 Human 触发 | 通过 `state_updates.retract` 修改知识状态 |
| **Observer**（`observer/*`） | 未处理报告、日志文件、候选 | 候选、`candidate_events`、事件 | 仅 `reports.observer_processed`（`mark_observer_processed`） | 无 | 无（只检测，不确认） | 无 |
| **Model**（Workflow/Dialogue/Search/Probe 输出） | 仅经 Engine 构建的脱敏 `DecisionContext` / 任务输入 | 通过计划提议任务、事实/假设/排除、`state_updates`、结论、等待提示 | 不能直接写 DB；提议经校验后由 Engine 提交 | 无 | 无（模型不能确认候选/知识） | 可提议 `retract`（经 Engine 校验后执行） |
| **Store**（`src/store.rs`） | 全部 DB 表 | 全部表插入（受调用方约束） | 全部表更新（受调用方约束） | 仅 `events` 裁剪、快照状态标记；无通用删除 | 无业务核验；只执行 SQL | 只执行调用方传入的状态更新 |
| **Database**（SQLite 文件/直接 SQL） | 全部 | 全部 | 全部 | 全部（含直接 DELETE） | 无 | 无约束（可任意改） |

**按数据类别的补充**：

| 数据类别 | Human/API | Engine | Observer | Model | Store | DB |
| --- | --- | --- | --- | --- | --- | --- |
| `problems` 工程/控制/预算 | 经控制/目标/消息 API 间接写 | 直接写 | 不可写 | 仅提议 | 执行 SQL | 任意 |
| `materials`/blobs | 上传/创建 | 写元数据/读 blob | 读日志/报告 | 仅经脱敏上下文 | 写元数据 | 任意 |
| `tasks`/`task_attempts`/`reports` | 触发/重试/恢复；读 | 写 | 读报告/写 observer 标记 | 提议任务；读报告摘要 | 写 | 任意 |
| `knowledge_items`/`knowledge_evidence` | 只读（无写 API） | 提交时写 | 不可写 | 提议 `state_updates` | 写 | 任意 |
| `candidates` | 确认/排除；读 | 读 | 检测/合并来源 | 只读上下文（`CandidateContext`） | 写 | 任意 |
| `events` | 读/SSE | 追加 | 追加（候选事件） | 不可见原始事件 | 追加/裁剪 | 任意 |
| `snapshots` | 读/恢复 | 写索引/校验 | 读日志/候选 | 经 `read_evidence` 读（脱敏） | 写索引 | 任意 |
| 配置/工具/密钥 | 读写（密钥掩码/写-only） | 读 | 不可见 | 仅使用脱敏配置 | 不管理 | 文件级 |

**权限缺口**：
- 无认证/授权；`bind` 可配置为非 loopback（`src/config.rs`/`main.rs`），此时任何网络可达者都可读写全部状态。
- 无 Host/Origin 校验（`docs/ACCEPTANCE.md:612` 也记录为已知问题）。
- 无操作者字段，无法审计“谁改的”。
- 知识无人工核验/撤回 API；模型是唯一知识写入口。
- `Store::candidate_decision` 与 `AppState::decide_candidate` 两套候选决策实现，前者仅测试使用，存在行为漂移风险。

### 7.2 事务边界与并发保护

| 检查项 | 现状 | 证据 |
| --- | --- | --- |
| 数据库事务边界 | `Store::with_tx` 在单连接 `Mutex` 下开启事务，闭包返回 `Ok` 后 `commit`，失败自动回滚；提交后若有变更才 `notify` | `src/store.rs:992-1009` |
| 单连接串行 | 所有读写经 `Mutex<Connection>`；同一进程内写操作串行 | `src/store.rs:388-394`、`1011-1017` |
| 多进程保护 | 数据目录 `flock` 独占；第二个进程启动失败 `data_dir_in_use` | `src/engine/mod.rs:42-77`、`285-289` |
| 乐观锁/版本检查 | `control`/`retry_task`/`restore_snapshot` 支持可选 `expected_control_version`；轮次提交检查 `target_revision`/`control_epoch`/`status`；`update_target`/`post_message`/`upload_materials`/`candidate_decision` 无版本检查 | `src/engine/actions.rs:1857-1860`、`2343-2346`、`2531-2534`；`src/engine/rounds.rs:1822-1874` |
| 重复提交 | `request_id` 幂等：创建题目（`problems.request_id`）、上传（`material_uploads`）、消息/目标（`messages.request_id`）、控制/重试/恢复/候选决策（`idempotency_requests`）；报告 finalize 按 `attempt_id UNIQUE` 幂等；候选事件按 `(problem_id,event_id)` 幂等；任务按 `(problem_id,dedupe_key)` 去重 | `src/store.rs:1207-1224`、`1327-1342`、`3980-4009`、`1974-1992`；`src/engine/actions.rs:1332-1364`、`1553-1569`、`1730-1745` |
| 部分事务失败 | `with_tx` 闭包内任一 `?` 返回错误则整个事务回滚；但跨多个事务的流程（创建/上传/恢复/初始指纹）可能部分完成 | `src/store.rs:998-1000`；`src/engine/actions.rs:898-915`、`955-968`、`2579-2674` |
| 服务异常退出 | WAL + `synchronous=NORMAL`；启动 `boot_recover_attempts` 标记中断、`recover_startup` 对账快照/取消排队/重放材料效果 | `src/store.rs:957-960`、`2261-2409`；`src/engine/mod.rs:593-646` |
| 数据库迁移失败 | `Store::open` 返回错误，`AppState::start` 失败，进程退出；无 schema 版本/备份/回滚；`backfill_knowledge_items` 非事务可能部分写入 | `src/store.rs:953-973`、`903-950`；`src/engine/mod.rs:285-289` |
| 历史记录与当前记录不一致 | 无统一对账；`events` 可裁剪；`state_json` 与 `knowledge_items` 可能不一致；`waiting_json` 与 `status` 可能不一致；`tasks.status` 与 late 报告分离 | 见 §3.1 第 7 条、§4.3.4、§5.2 第 9 条 |

### 7.3 关键并发/一致性细节

- **同一题目同一时刻只提交一轮决策**：`Runtime.active_rounds` 内存锁 + `begin_round`（`src/engine/mod.rs:115-144`、`1240-1270`）；`decision_runs` 有 `UNIQUE(problem_id, round_no)`；但 `begin_round` 是进程内内存锁，重启后丢失；单进程 + 数据目录锁保证不会多进程并发。
- **推理期间新输入**：`run_round` 捕获 `input_revision` 和 pending report/message ids；提交时只标记捕获的 ids 为已处理（`src/engine/rounds.rs:1877-1888`），`decided_revision` 设为捕获的 `input_revision`（`2265-2284`）；新输入保持 pending，下一轮处理。
- **控制变化丢弃旧答复**：`commit_round_tx` 检查 `status` 是否 `stopping/stopped/completed/ended`、`control_epoch` 是否变化、`target_revision` 是否变化；不检查 `control_version`/`input_revision`（`src/engine/rounds.rs:1822-1874`）。因此暂停期间旧轮次仍可提交（`paused` 被允许，`1869`）。
- **任务 claim 与预算检查同事务**：`claim_next_attempt_excluding` 在事务内检查全局 running 数、题目状态、`problem_limit_reached_tx`（`src/store.rs:2437-2589`、`410-441`）。
- **报告 finalize 幂等**：`attempt_id UNIQUE` + 先查后插；重复 finalize 返回已有报告，不重复写事件/快照（`src/store.rs:3980-4009`）。
- **快照先文件后索引**：`write_attempt_snapshot` 写临时目录、原子 rename、清单；`finalize_attempt_tx` 再插入 `snapshots` 索引；启动对账清理未索引目录（`src/snapshots/mod.rs:330-415`；`src/executor/mod.rs:600-736`；`src/engine/mod.rs:600-623`）。
- **恢复快照**：`restore_snapshot` 在 DB 事务闭包内同步执行 `restore_into_workspace`（校验清单/哈希/路径，写入新 attempt 工作区），再插入新 attempt/更新任务/状态/事件（`src/engine/actions.rs:2522-2674`）。若 DB 提交失败，已写入的工作区目录成为孤儿（启动对账只清理快照目录，不清理 attempt 工作区）。
- **创建/上传的 blob 先写**：`create_problem`/`upload_materials` 先写 blob 文件，再执行 DB 事务（`src/engine/actions.rs:898-903`、`955-963`）；若 DB 事务失败，留下未引用 blob（内容寻址，后续同内容可复用，但无 GC）。
- **初始指纹/材料效果在 DB 事务之后**：`ensure_initial_fingerprints` 与 `apply_material_effects` 是独立事务（`src/engine/actions.rs:913-915`、`964-968`）；崩溃可能留下“题目/材料已存但指纹/重排未执行”。`recover_startup` 只对 `running` 题目调用 `apply_material_effects`（`src/engine/mod.rs:641-643`），不补初始指纹。
- **事件与业务同事务**：多数 `append_event_tx` 在 `with_tx` 闭包内；事件序号由 `problems.last_event_seq` 在事务内递增（`src/store.rs:1032-1064`），单连接串行保证不重复。

---

## 8. 数据版本及生命周期

### 8.1 版本字段汇总

| 表 | 版本/修订字段 | 语义 | 证据 |
| --- | --- | --- | --- |
| `problems` | `target_revision` | 目标更新次数 | `src/store.rs:28`；`src/engine/actions.rs:1771` |
| `problems` | `control_version` | 控制/状态转换版本（乐观锁） | `src/store.rs:30`；多处 UPDATE |
| `problems` | `control_epoch` | 控制纪元（stop/restart/finish 递增） | `src/store.rs:31`；`src/engine/actions.rs:1990`、`2021`、`2109` |
| `problems` | `input_revision` / `decided_revision` | 输入修订/已决策修订 | `src/store.rs:42-43`；`src/engine/rounds.rs:2265-2284` |
| `materials` | `version_no` | 同题目同文件名版本号 | `src/store.rs:56`、`1256-1260` |
| `task_attempts` | `attempt_no` | 同任务尝试号 | `src/store.rs:119`、`132` |
| `decision_runs` | `round_no`、`target_revision`、`input_revision`、`control_epoch` | 轮次与输入快照 | `src/store.rs:229-234` |
| `snapshots` | `attempt_no`；清单 `format_version` | 尝试号/清单格式 | `src/store.rs:278`；`src/types.rs:1996` |
| `knowledge_items` | 无版本号；`created_round`/`updated_round` | 轮次标记 | `src/store.rs:208-209` |
| `reports`/`messages`/`conclusions`/`candidates`/`fingerprints`/`events` | 无版本号（`events.seq` 是序号） | — | `src/store.rs:137-296` |

### 8.2 生命周期

| 对象 | 生命周期状态 | 转换/保留 | 证据 |
| --- | --- | --- | --- |
| 题目 | `running`/`paused`/`stopping`/`stopped`/`waiting_user`/`completed`/`ended` | 见 §4.2.2；终态 `completed`/`ended`；无删除 | `src/types.rs:41-84`；`src/engine/actions.rs` |
| 任务 | `queued`/`running`/`completed`/`failed`/`waiting_material`/`cancelled`/`interrupted` | 每次重试新建 attempt；任务行保留 | `src/types.rs:641-676`；`src/store.rs:4097-4101` |
| 尝试 | `queued`/`running`/`completed`/`failed`/`waiting_material`/`cancelled`/`interrupted`/`superseded` | 恢复快照可把旧 queued 尝试标 `superseded`（`src/engine/actions.rs:2597-2603`） | `src/types.rs:678-712` |
| 报告 | `completed`/`failed`/`waiting_material`/`cancelled`/`interrupted` | 一次尝试一份；late 报告 `processed_round=-1`；不删除 | `src/types.rs:714-754`；`src/store.rs:4040` |
| 候选 | `pending`/`confirmed`/`excluded` | 人工 confirm/exclude；excluded 不再提醒但可合并来源；可再次 confirm/exclude（无状态机限制） | `src/types.rs:805-821`；`src/store.rs:1923-1935`、`2030-2048` |
| 知识 | `active`/`superseded`/`retracted` | 仅 `active -> superseded/retracted`；无恢复；无删除 | `src/store.rs:612-626`；`src/engine/rounds.rs:2069-2108` |
| 快照 | `ready`/`invalid` | 启动对账可标 `invalid`；不删除索引 | `src/store.rs:279`、`1542-1553`；`src/engine/mod.rs:603-609` |
| 事件 | 追加；按 `event_retention` 裁剪 | `min_event_seq` 记录窗口 | `src/store.rs:1024-1072` |
| 材料 | 版本递增；无删除 | 同 `(filename, sha256)` 复用；`share_allowed` 可升级 | `src/store.rs:1355-1400` |
| 幂等记录 | 永久保留 | 无清理 | `src/store.rs:71-76`、`298-304` |

### 8.3 迁移与生命周期保留

- 旧库 `problems` 仅迁移 `model_retry_count` 列（`src/store.rs:448-465`）；新表通过 `CREATE TABLE IF NOT EXISTS` 创建。
- 旧知识从 `state_json` 回填为 active，无法保留旧生命周期（旧格式无生命周期）；回填条目无证据、`created_round=0`（`src/store.rs:903-950`）。
- 回填非事务：部分失败后 count>0 跳过，可能永久缺失（见 §4.3.2 第 12 条）。
- 没有迁移版本号，无法判断数据库处于哪个 schema 版本；未来新增列/表需要继续手写 `PRAGMA table_info` 检查。

---

## 9. 历史审计与权限

### 9.1 审计能力现状

| 审计要求 | 现状 | 证据 |
| --- | --- | --- |
| 谁改的（操作者） | **无**；所有表无 actor/operator 字段；事件 payload 无操作者 | `src/store.rs:22-310`；`src/engine/actions.rs`、`rounds.rs`、`mod.rs` |
| 何时改的 | 多数表有 `created_at`/`updated_at`/`started_at`/`finished_at`/`decided_at`；部分表只有 `created_at` | 见 §2.2 各表 |
| 改了什么（前后值） | 仅部分保留：`messages`/`conclusions`/`reports` 不可变；`decision_runs.plan_json` 保留模型计划；`task_attempts` 保留旧尝试；`snapshots` 保留文件；目标/状态/预算/知识状态无前后对照 | §5.2 第 6 条 |
| 为什么改（原因） | 部分事件有 `reason`/`error_code`/`waiting_reason`/`note`；知识 retract/supersede、目标更新、暂停/停止、预算调整无原因 | `src/engine/rounds.rs:1957-2003`、`2542-2565`；`src/engine/actions.rs:1872-1879`、`2115-2128` |
| 审计与业务同事务 | 多数是；例外见 §5.2 第 10 条 | `src/store.rs:1024-1072`；`src/engine/*` |
| 历史可裁剪 | `events` 可被 `event_retention` 裁剪；其他表不清理 | `src/store.rs:1048-1060` |
| 历史可恢复 | 仅任务工作区快照可恢复；工程定义/知识状态不可按版本恢复 | `src/engine/actions.rs:2468-2678`；无 `project_revisions`/`knowledge_revisions` |
| 历史与当前一致性 | 无统一对账；`state_json` vs `knowledge_items`、`waiting_json` vs `status`、`tasks.status` vs late 报告等可能不一致 | §3.1 第 7 条、§4.3.4、§5.2 第 9 条 |

### 9.2 权限与数据保护现状

- **本地 API 无认证**：`src/http.rs:61-179` 未安装认证/授权中间件；`security_headers` 只设置 CSP/X-Content-Type-Options/X-Frame-Options/Referrer-Policy（`src/http.rs:182-197`）。默认 `bind` 为 `127.0.0.1:8787`（`src/config.rs`/`README.md`），但可配置为其他地址。
- **无 Host/Origin 校验**：`docs/ACCEPTANCE.md:612` 记录“未校验 Host/Origin，存在 DNS rebinding/CSRF 风险”；代码中 `security_headers` 未做校验。
- **配置密钥**：`GET /api/config` 掩码返回（`src/config_api.rs:1-4`）；`config.toml`/`tools.toml`/`ssh_hosts.toml`/`model_profiles.toml` 原子写入并设置 `0600`（`src/config_api.rs:1429-1465`；`src/tools/store.rs`；`src/config_profiles.rs:666-711`）。
- **数据库/数据文件权限**：`baton.db`、`blobs/`、`problems/` 目录未设置 `0600`/`0700`（代码中无 chmod）；依赖运行用户与目录默认权限。`data_dir` 由 `create_dir_all` 创建（`src/engine/mod.rs:285`）。
- **外发脱敏**：`privacy::sanitize_text` 对私有标记、密钥模式、flag 模式做替换（`src/privacy.rs`）；`DecisionContext` 构建时对材料/报告/任务/候选/知识/结论做脱敏和截断（`src/engine/rounds.rs:1513-1727`）；`read_evidence` 输出经 `sanitize_text`（`src/executor/tasks.rs:3000-3022`）。这是**外发/输出脱敏**，不是本地访问控制。
- **派生副本**：`report_digests` 未脱敏落库（`src/store.rs:752-786`）；`events` payload 含候选值/摘录；`conclusions`/`messages`/`reports` 原文；`snapshots`/`blobs` 原始文件。本地 API 可读取这些内容；无记录级 ACL。
- **导出**：工具导出对敏感值脱敏（`tests/tools_import.rs`）；配置读取掩码；没有题目状态/知识导出接口；直接复制 `data_dir` 会得到全部原始数据。

---

## 10. V2 设计与现实实现的差异

> **重要限制**：V2 设计稿正文不在仓库中（全仓搜索 `project_revisions`/`knowledge_revisions`/`state_changes`/`open_issues`/`task_rationales` 仅命中本文档/无源码命中）。以下对比基于任务说明中列出的五个逻辑领域、V2 表名和字段名，以及当前源码；设计稿的具体条款、字段类型、约束和迁移计划**无法确认**。

| V2 设计 | 现有实现 | 完成程度 | 是否重复设计 | 数据兼容风险 |
| --- | --- | --- | --- | --- |
| **Project**（工程定义、修订、scope/constraints/acceptance/stop_conditions/budget） | `problems`（`title`/`target`/`target_revision`/`budget_json`/`private_markers_json`）+ `messages(kind=target_update)` + `events(target_updated)`；无 `project_revisions`、无 `project_revision`、无 `scope`/`constraints`/`acceptance_criteria`/`stop_conditions` | **部分实现**：基础字段有；修订历史/结构化约束/验收/停止条件缺失 | 若 V2 新增 `project_revisions`，会与 `target_revision`/`control_version`/`control_epoch`/`input_revision` 形成重复版本源；`target` 更新历史目前只在 messages/events | 高：旧 `target` 历史不完整；`target_revision` 与 V2 `project_revision` 语义需映射；`update_target` 无 `expected_control_version`；直接迁移可能丢失旧 target 历史 |
| **Status**（当前状态、等待/阻塞、完成、预算/用量、生命周期） | `problems.status`/`waiting_json`/`outcome`/`completion_json`/`budget_json`/`usage_json` + `events` + `decision_runs`；无 `open_issues`、无统一状态转换入口、无状态历史表 | **大部分运行时状态已实现**；统一入口/历史/结构化阻塞缺失 | 若 V2 新增 `open_issues`/`state_changes`，会与 `waiting_json`、`reports.blockers_json`、`events` 重复；`waiting_json` 在 pause 时被清空 | 中高：`waiting_json` 是单对象、会被清空；`reports.blockers_json` 是报告级；`tasks.status='waiting_material'` 是任务级；V2 若引入独立 issue 表需定义迁移与合并规则；`status` 枚举/转换需兼容现有 7 状态 |
| **Knowledge**（知识条目、生命周期、验证、证据、版本） | `knowledge_items` + `knowledge_evidence` + `state_updates`（add/retract/supersede）+ `problems.state_json` 兼容摘要 + `DecisionContext.knowledge` + WebUI 展示 | **部分实现**：规范化条目/证据/基本生命周期已落地；无独立版本、无 verification/verified_by/verified_at、无 nature、无 run_id/project_revision/material_versions、无操作者/原因、无人工核验/撤回 API | 若 V2 新增 `knowledge_revisions`/`state_changes`，会与 `knowledge_items.supersedes`、`decision_runs.plan_json`、`conclusions` 重复；`state_json` 已是兼容摘要，若 V2 再定义“状态快照”会形成第三份权威 | **高**：现有 `knowledge_items` 无版本号/唯一文本约束；旧版 `state_json` 与 `knowledge_items` 双写；迁移需处理 active/superseded/retracted 与旧 `state_json` 的映射；材料版本维度缺失；retract 复活/旧版覆盖问题 |
| **History**（事件、消息、结论、决策轮次、报告、快照、审计） | `events`（可裁剪）、`messages`、`conclusions`、`decision_runs`、`reports`/`report_digests`、`snapshots`、`tasks`/`task_attempts`、`candidates`/`candidate_events` | **部分实现**：记录种类多；无统一审计模型、无操作者、无前后值、无恢复接口；`events` 可裁剪；`problem_restarts` 未使用 | 若 V2 新增 `state_changes`/统一审计表，会与 `events`/`decision_runs`/`conclusions` 重复；`events` 已有 SSE/序号/裁剪语义 | 中高：`event_retention` 会删除旧事件；`events` payload 结构无 schema 版本；V2 迁移需保留现有事件序号/`min_event_seq` 语义；无操作者字段需补历史默认值 |
| **Evidence**（原始/观察/派生/判断、引用、版本、权限） | `knowledge_evidence`（多态引用）、`conclusions.evidence_json`、`reports.candidates_json`、`candidates.sources_json`、`fingerprints.candidates_json`、`completion_json.evidence`、`report_digests`、`snapshots` 清单、`read_evidence` 工具 | **部分实现**：引用与读取工具已有；无统一 Evidence 表/ID、无版本固定（除 material）、无来源/支持关系分离、无 ACL、无悬空引用校验 | 若 V2 新增统一 Evidence 表，会与 `knowledge_evidence`/`candidates.sources_json`/`conclusions.evidence_json` 重复；`read_evidence` 已是只读工具，不需要重复建设 | 中高：多态引用无外键；`source`/`probe`/`ref` 自由字符串；`material_version_id` 仅 material；迁移需把现有字符串引用解析/映射；历史副本权限缺失 |

### 10.1 已经实现、无须重复建设的部分

- SQLite 单连接事务框架、`with_tx`、事件同事务追加、提交后通知（`src/store.rs:992-1072`）。
- 题目/任务/尝试/报告/快照/候选/决策轮次/消息/结论的持久化与幂等（`src/store.rs:22-310`；`src/engine/actions.rs`）。
- 快照写入/校验/恢复/启动对账（`src/snapshots/mod.rs`）。
- 规范化知识表 + 证据引用 + `state_updates` 校验/提交（`src/store.rs:200-224`、`549-749`；`src/engine/rounds.rs:2064-2196`；`src/workflow/validate.rs:333-531`）。
- `read_evidence` 只读证据读取（`src/executor/tasks.rs:3048-3382`；`src/tools/mod.rs:2247`）。
- 外发脱敏（`src/privacy.rs`；`src/engine/rounds.rs:1513-1727`）。
- 候选检测/人工确认/排除/事件幂等（`src/store.rs:1900-2114`；`src/observer/mod.rs`）。
- 配置/工具/模型方案的原子写入与 0600（`src/config_api.rs:1429-1474`；`src/tools/store.rs`；`src/config_profiles.rs:666-711`）。

### 10.2 可以复用现有数据结构的部分

- `knowledge_items`/`knowledge_evidence` 可作为 V2 Knowledge 的基础表，补充版本/验证/操作者/材料版本字段或子表。
- `problems` 的 `target_revision`/`control_version`/`control_epoch`/`input_revision` 可作为 V2 Project/Status 的兼容基础，但需明确映射，避免新增重复版本源。
- `decision_runs.plan_json`/`conclusions`/`messages`/`reports`/`snapshots` 可作为 V2 History 的现有来源。
- `events` 可作为统一事件流基础，但需解决裁剪、操作者、前后值、schema 版本问题。
- `knowledge_evidence` + `CandidateSource` + `SnapshotManifest` 可作为 V2 Evidence 的现有引用来源。
- `report_digests` 可作为派生摘要缓存，不必重复建设。

### 10.3 与现有状态语义冲突的部分

- V2 `project_revision` 与现有 `target_revision`/`control_version`/`control_epoch`/`input_revision` 的语义冲突：现有四个版本字段各自递增条件不同，没有统一“工程修订”。
- V2 `Knowledge` 若把 `nature`/`verification`/`lifecycle` 作为独立字段，与现有 `kind`/`status`/`confidence`/`verify_by` 语义重叠；现有 `status` 已兼任 lifecycle，`verify_by` 只是提示文本。
- V2 `Status` 若引入 `open_issues`/`blockers`，与现有 `waiting_json`（单对象、pause 清空）、`reports.blockers_json`（报告级）、`tasks.status='waiting_material'`（任务级）重叠；需要明确哪一个是权威。
- V2 `History` 若引入 `state_changes`，与现有 `events` + `decision_runs` + `conclusions` 重叠；`events` 已有 SSE/序号/裁剪语义。
- V2 `Evidence` 若引入统一 Evidence 表，与 `knowledge_evidence` + `candidates.sources_json` + `conclusions.evidence_json` + `completion_json.evidence` 重叠；现有引用是字符串/多态，无统一 ID。
- V2 `Project` 若引入 `scope`/`constraints`/`acceptance_criteria`/`stop_conditions`，现有 `target` 是自由文本，预算/轮次上限是唯一“停止条件”；需要定义与现有 `target`/`budget`/`max_rounds_per_problem` 的关系。

### 10.4 可能破坏历史数据的部分

- 若 V2 直接替换 `problems.state_json` 或 `knowledge_items` 而不迁移旧数据：旧 `state_json` 中的 facts/assumptions/excluded 会丢失；`backfill_knowledge_items` 只在 `knowledge_items` 为空时运行，已有部分数据时不会补全。
- 若 V2 新增 `project_revisions` 但不迁移现有 `target` 历史：初始 target 从未存入 messages，旧目标无法恢复；`target_revision` 当前值需映射为初始 revision。
- 若 V2 修改 `status` 枚举/转换：现有 `stopping -> completed/ended`、`stopped -> completed/ended` 等路径需要兼容；旧数据库中的 `status` 字符串需映射。
- 若 V2 修改 `events` 结构/裁剪语义：现有 `min_event_seq`/`history_expired`/SSE `Last-Event-ID` 语义需保留；旧事件 payload 无 schema 版本。
- 若 V2 把 `knowledge_evidence` 迁移到统一 Evidence 表：现有 `source`/`probe`/`ref` 自由字符串、无效引用被静默丢弃的历史数据需要定义迁移策略。
- 若 V2 修改 `candidates`/`reports` 结构：现有 `sources_json`/`candidates_json` 是 JSON 字符串，需兼容读取与回填。

### 10.5 可能造成重复权威来源的部分

- `problems.state_json` vs `knowledge_items`（已存在双权威）。
- V2 `project_revisions` vs `target_revision`/`control_version`/`control_epoch`/`input_revision`。
- V2 `open_issues` vs `waiting_json`/`reports.blockers_json`/`tasks.status`。
- V2 `state_changes` vs `events`/`decision_runs`/`conclusions`。
- V2 `knowledge_revisions` vs `knowledge_items.supersedes`/`decision_runs.plan_json`。
- V2 统一 Evidence 表 vs `knowledge_evidence`/`candidates.sources_json`/`conclusions.evidence_json`/`completion_json.evidence`。

### 10.6 尚未考虑数据兼容性的部分（基于现有代码缺口推断）

- 没有 schema 版本/迁移框架；V2 新增表/列需要自行实现幂等迁移与失败恢复。
- 没有 `project_revisions`/`knowledge_revisions` 的旧数据来源；无法从现有表完整重建历史版本。
- 没有操作者字段；V2 审计若要求 actor，旧记录只能填“未知/系统”。
- 没有知识条目的材料版本维度；V2 若要求按材料版本隔离知识，旧条目无法自动拆分。
- 没有统一 Evidence ID；V2 若要求稳定 Evidence 身份，旧字符串引用需解析/映射。
- 没有删除/保留策略；V2 若引入归档/清理，需定义与现有 `event_retention`、快照对账、blob 无 GC 的关系。

---

## 11. 现有测试覆盖

> 本次只检查已有测试内容，未运行测试（避免任何可能的写入）。测试数量与结果引用 `docs/ACCEPTANCE.md` 的记录：2026-12-22 第 28 节记录 `cargo test` 599 passed（444 lib + 155 集成）；本次未复跑。

### 11.1 覆盖矩阵

| 检查项 | 已有自动化测试 | 仅人工验证 | 没有测试 | 无法确认 | 证据 |
| --- | --- | --- | --- | --- | --- |
| 数据库初始化 | 是：`store::tests::create_is_idempotent_and_events_have_sequence`（`src/store.rs:4904`）；大量集成测试通过 `TestApp` 启动 `Store::open` | — | 无独立“空库建表 19 张表”断言 | — | `src/store.rs:4904`；`tests/common/mod.rs` |
| Schema 迁移 | 部分：`store::tests::legacy_problems_table_is_migrated_with_model_retry_count`（`src/store.rs:5008`）只覆盖 `problems.model_retry_count` | — | 无 `knowledge_items`/`knowledge_evidence`/`report_digests` 建表迁移测试；无 `backfill_knowledge_items` 测试；无 `backfill_report_digests` 测试；无部分失败/崩溃回填测试 | 旧库实际形态未知 | `src/store.rs:448-465`、`5008-5099` |
| 旧版本兼容 | 部分：`tests/state_passing.rs::legacy_plan_sync_attaches_round_evidence_refs`（357-407）覆盖旧版计划同步；`tests/ec07_failures.rs` 覆盖旧版/真实模式；`tests/model_profiles.rs` 覆盖旧方案文件兼容 | — | 无旧 `state_json` 回填生命周期测试；无旧版 assumptions 替换/上限/精确匹配 bug 测试；无旧 `state_json` 与 `knowledge_items` 混合路径测试 | — | `tests/state_passing.rs:357-407`；`src/store.rs:694-749`、`903-950` |
| 知识生命周期 | 部分：`tests/state_passing.rs::structured_state_updates_persist_and_reach_next_context`（24-191）覆盖 add/retract/supersede、历史状态、兼容 state 视图、下一轮上下文；`workflow::validate::tests::state_updates_validate_evidence_and_lifecycle_fields`（`src/workflow/validate.rs:1105`）覆盖校验 | — | 无去重（规范化文本）测试；无跨材料版本合并测试；无 retract 复活测试；无旧版同步 supersede 测试；无 `supersedes` 断裂测试；无证据合并时间戳测试；无人工确认保护测试（无此功能） | — | `tests/state_passing.rs:24-191`；`src/workflow/validate.rs:1105-1155` |
| 事务回滚 | 部分：`tests/ec05_crash_recovery.rs` 覆盖崩溃前/后提交、快照写失败；`tests/m2_recovery.rs` 覆盖重启恢复；`tests/ec04_idempotency.rs` 覆盖重复提交 | — | 无显式注入“事务中途失败回滚”的单元测试（依赖 `with_tx` 语义）；无跨事务流程（创建/上传/初始指纹/恢复）部分失败测试 | — | `tests/ec05_crash_recovery.rs`；`tests/m2_recovery.rs`；`tests/ec04_idempotency.rs` |
| 并发修改 | 是：`tests/m2_concurrency.rs`（6 任务 5 worker）、`tests/ec09_12_materials.rs`（EC-12）、`tests/ec17`（`tests/ec16_18_lifecycle.rs:933` 两个并发 resume）、`tests/report_batching.rs`、`tests/candidate_multi.rs` | — | 无多进程并发测试（数据目录锁有代码但无集成测试）；无 `update_target` 并发测试；无知识提交并发测试 | — | `tests/m2_concurrency.rs`；`tests/ec16_18_lifecycle.rs:933`；`src/engine/mod.rs:42-77` |
| 版本冲突 | 是：`tests/ec04_idempotency.rs`（stale `expected_control_version`、重复控制/重试/恢复）、`tests/ec03_target.rs`（目标更新丢弃旧轮次）、`tests/ec16_18_lifecycle.rs:933`（并发 resume）、`tests/ec04_idempotency.rs:1214`（旧轮次不覆盖恢复的新轮次） | — | 无 `update_target` 无版本保护的冲突测试；无 `control_version` 与 `target_revision` 交叉冲突测试 | — | `tests/ec04_idempotency.rs`；`tests/ec03_target.rs`；`tests/ec16_18_lifecycle.rs:933` |
| 权限隔离 | 部分：`tests/ec08_security.rs` 覆盖外发脱敏/注入/密钥不泄漏；`tests/m2_recovery.rs:760` 跨题快照拒绝；`tests/state_passing.rs:300` 跨题快照读取拒绝；`src/observer/tests.rs` 跨题候选引用拒绝 | — | 无 HTTP 认证/授权测试（无认证功能）；无 Host/Origin 校验测试（无此功能）；无本地 API 记录级权限测试（无此功能） | — | `tests/ec08_security.rs`；`tests/m2_recovery.rs:760`；`tests/state_passing.rs:300`；`src/observer/tests.rs:984-1063` |
| 历史保留 | 部分：`store::tests::event_retention_reports_history_expired`（`src/store.rs:5102`）；`tests/ec16_18_lifecycle.rs:517`（history_expired 410 + SSE reset）；`tests/ec05_crash_recovery.rs`（恢复保留快照/报告） | — | 无知识历史恢复测试（无此功能）；无目标/控制/预算历史测试（无此功能）；无 `report_digests` 回填测试 | — | `src/store.rs:5102-5123`；`tests/ec16_18_lifecycle.rs:517` |
| 引用有效性 | 部分：`src/observer/tests.rs` 覆盖候选事件跨题 task/report/material 拒绝；`tests/state_passing.rs` 覆盖跨题快照拒绝；`tests/ec13_15_consistency.rs` 覆盖来源合并/冲突；`tests/ec06_candidates.rs` 覆盖候选来源合并 | — | 无 `knowledge_evidence` 无效引用丢弃测试；无 `source`/`probe`/`ref` 自由引用测试；无悬空引用测试（无删除功能）；无 `attempt_id` 跨题校验测试（代码未校验） | — | `src/observer/tests.rs:984-1063`；`tests/state_passing.rs:300`；`tests/ec13_15_consistency.rs` |
| 知识证据/`read_evidence` | 是：`tests/state_passing.rs::read_evidence_reads_report_log_snapshot_and_ledger`（194-297）、`read_evidence_rejects_cross_problem_snapshot`（300-354）；`tests/state_passing.rs` 覆盖结构化证据引用 | — | 无 `read_evidence` 二进制/offset 边界测试（`docs/ACCEPTANCE.md:898` 声称有 `slice_text_lines_honours_offset_and_budget` 单测，但本次未在测试列表定位到；可能在 `src/executor/tasks.rs` 内） | 该单测是否存在需确认 | `tests/state_passing.rs:194-354`；`docs/ACCEPTANCE.md:898` |
| 候选/观察 | 是：`tests/ec06_candidates.rs`、`tests/candidate_multi.rs`、`src/observer/tests.rs` | — | — | — | 上述文件 |
| 快照完整性 | 是：`src/snapshots/mod.rs` 多个单测（篡改/路径穿越/符号链接/写入失败/恢复/对账/权限）；`tests/ec05_crash_recovery.rs`、`tests/m2_recovery.rs` | — | — | — | `src/snapshots/mod.rs:1427-2140`；`tests/ec05_crash_recovery.rs`；`tests/m2_recovery.rs` |
| 配置/工具持久化 | 是：`tests/model_profiles.rs`、`tests/tools_crud.rs`、`tests/tools_storage.rs`、`tests/tools_import.rs`、`tests/tools_mcp.rs`、`tests/tools_ssh.rs` | — | — | — | 上述文件 |

### 11.2 测试缺口总结

1. **知识迁移/回填**：没有 `backfill_knowledge_items`、`backfill_report_digests`、部分失败/崩溃恢复测试。
2. **知识生命周期边界**：没有去重、跨材料版本合并、retract 复活、旧版同步 supersede、`supersedes` 断裂、证据合并时间戳测试。
3. **旧版/新版混合路径**：没有 `state_updates` 与旧版 `facts/assumptions/excluded` 交替使用导致 `state_json` 与 `knowledge_items` 分叉的测试。
4. **版本来源冲突**：没有 `update_target` 并发/无版本保护测试，没有 `control_version`/`target_revision`/`control_epoch` 交叉测试。
5. **权限**：没有认证/授权测试（功能不存在），没有本地 API 记录级权限测试（功能不存在）。
6. **历史**：没有工程定义/知识状态按版本恢复测试（功能不存在），没有操作者审计测试（字段不存在）。
7. **多进程**：数据目录锁只有代码，没有集成测试。

---

## 12. 风险清单（P0 / P1 / P2）

### P0（数据正确性/权威冲突，建议优先处理）

| # | 风险 | 证据 | 影响 |
| --- | --- | --- | --- |
| P0-1 | `problems.state_json` 与 `knowledge_items` 双权威，混合路径无一致性校验 | `src/engine/rounds.rs:2067-2196`；`src/store.rs:694-749`、`1806-1826`；`src/workflow/llm.rs:98` | 同一知识可能有两个不同版本；模型/API 看到不一致状态；无法判断哪个是最终解释 |
| P0-2 | 旧版同步用精确匹配判断保留、用规范化匹配判断插入，导致“已匹配条目仍被 superseded” | `src/store.rs:727-733`、`742-746` | 知识丢失/重复历史；`state_json` 与 `knowledge_items` 分叉 |
| P0-3 | 旧版路径 `assumptions` 完全替换、`facts`/`excluded` 300 条上限且旧值优先 | `src/engine/rounds.rs:2182-2184`；`merge_unique` `2669-2684`；`src/store.rs:742-746` | 模型省略即丢失；新事实被旧事实挤出；知识表被错误 supersede |
| P0-4 | 知识无独立版本/历史/操作者/原因；状态原地覆盖；知识变化不写事件 | `src/store.rs:200-224`、`612-626`；`src/engine/rounds.rs:2064-2196` | 无法审计、无法恢复历史知识、无法追责 |
| P0-5 | 知识去重忽略材料版本与证据，跨版本同名知识合并 | `src/store.rs:563-580`；无 `material_versions` 字段 | 旧材料版本知识被当作当前版本知识；证据混合；无法按版本隔离 |
| P0-6 | retracted/superseded 文本可被重新 add 为 active（复活），无唯一约束/墓碑检查 | `src/store.rs:563`、`585-609`；无唯一约束 | 已撤销知识复活；历史状态与当前状态矛盾 |
| P0-7 | `backfill_knowledge_items` 非事务、count>0 跳过，部分失败永久缺失 | `src/store.rs:903-950`、`961-964` | 旧数据迁移不完整；无 schema 版本无法检测 |

### P1（一致性/审计/权限，影响治理与可恢复性）

| # | 风险 | 证据 | 影响 |
| --- | --- | --- | --- |
| P1-1 | 状态维护无统一入口，多处直接 SQL 更新 `problems` | `src/engine/actions.rs`、`mod.rs`、`rounds.rs`、`store.rs` 多处 | 转换规则分散，易遗漏清空/递增/事件；难以验证状态机 |
| P1-2 | `waiting_json` 在 pause 时被清空；`waiting_reason` 无条件暴露 | `src/engine/actions.rs:1869`；`src/store.rs:2922-2979` | 暂停后等待原因丢失；API 可能返回与状态不一致的 waiting_reason |
| P1-3 | `resume` 从 `waiting_user` 设置 `retry_granted=1`，可能绕过缺材料报告抑制并触发模型轮次 | `src/engine/actions.rs:1902-1907`；`src/engine/mod.rs:995` | 仅缺材料时恢复也可能产生模型调用/费用；阻塞未解决却重新决策 |
| P1-4 | `update_target`/`post_message`/`upload_materials`/`candidate_decision` 无 `expected_control_version` | `src/types.rs:1906-1913`、`1896-1904`；`src/engine/actions.rs:1704-1806`、`1524-1702`、`2164-2258` | 并发/旧页面提交最后写入者胜；无冲突提示 |
| P1-5 | 无操作者字段；审计记录无 actor；部分事件无原因 | `src/store.rs:22-310`；`src/engine/actions.rs` | 无法区分 Human/Engine/Observer/Model；审计不可追责 |
| P1-6 | 知识状态变化、快照状态、observer 处理、指纹、用量等不写事件 | `src/engine/rounds.rs:2064-2196`；`src/store.rs:1542-1553`、`2172-2187`、`1423-1504` | 事件流不能完整还原历史；与业务表不一致 |
| P1-7 | `events` 可被 `event_retention` 裁剪；裁剪后历史不完整 | `src/store.rs:1048-1060`、`1074-1105` | 审计/SSE 补取受限；无归档 |
| P1-8 | 无认证/授权、无 Host/Origin 校验；`bind` 可配置 | `src/http.rs:61-179`、`182-197`；`docs/ACCEPTANCE.md:612` | 本机/网络可达者可读写全部状态与配置；CSRF/DNS rebinding 风险 |
| P1-9 | 数据库/数据文件无显式权限；`report_digests`/`events` 含未脱敏原始内容 | `src/store.rs:752-786`、`2086-2102`；无 chmod | 本机其他用户/复制文件可能读取敏感内容；无记录级 ACL |
| P1-10 | 跨事务流程（创建/上传/初始指纹/材料效果/恢复快照）可能部分完成；恢复快照 FS 操作不受 DB 回滚保护 | `src/engine/actions.rs:898-915`、`955-968`、`2579-2674`；`src/engine/mod.rs:641-643` | 崩溃/失败后状态不一致；孤儿 blob/工作区；初始指纹缺失 |
| P1-11 | `problem_restarts` 未使用、`fingerprints.query_json` 恒 null、`Store::candidate_decision` 仅测试使用 | `src/store.rs:306-309`、`1440`、`1476`、`1900-1954` | 死代码/误导性 schema；两套候选决策实现可能漂移 |
| P1-12 | `knowledge_evidence` 无目标外键；`source`/`probe`/`ref` 不校验；`attempt_id` 跨题不校验 | `src/store.rs:216-224`、`509-510`；`src/observer/mod.rs:188-190` | 直接 DB 操作/未来删除会产生悬空引用；跨题 attempt 引用可写入 |

### P2（改进项/低风险）

| # | 风险 | 证据 | 影响 |
| --- | --- | --- | --- |
| P2-1 | 无 schema 版本/迁移框架；仅 `model_retry_count` 有列迁移 | `src/store.rs:448-465` | 未来 schema 变更易遗漏/不可追踪 |
| P2-2 | 知识证据合并命中时不更新 `updated_at`/`updated_round` | `src/store.rs:577-583`、`519-539` | 时间戳不能反映证据变化 |
| P2-3 | `state_json` facts 上限 300，assumptions/excluded 无上限；`bounded_state_list` 40 条/10k 字符 | `src/engine/rounds.rs:2168-2176`、`1209-1211`、`1430-1455` | 上下文与 API 视图截断不一致；模型看到的事实可能少于知识表 |
| P2-4 | `bounded_knowledge_items` 最多 60 条/12k 字符；`workflow/llm.rs` 压缩最多 40 条 | `src/engine/rounds.rs:1457-1511`；`src/workflow/llm.rs:498`、`691-701` | 大量知识时旧条目/证据被截断；模型可能看不到关键知识 |
| P2-5 | `knowledge_items.kind`/`status`/`confidence` 无 CHECK 约束 | `src/store.rs:200-214` | 直接 DB 写入可产生非法值；读取时按字符串匹配 |
| P2-6 | `materials.share_allowed` 可被后续上传从 0 升级为 1，无历史 | `src/store.rs:1363-1369` | 分享策略变更不可审计；旧材料可能被意外允许外发 |
| P2-7 | `report_digests` 用 `INSERT OR REPLACE`，若报告内容未来可变会覆盖摘要 | `src/store.rs:788-805` | 当前报告内容不可变，风险低；未来扩展需注意 |
| P2-8 | `candidate_decision` 无 `expected_control_version`，可反复 confirm/exclude | `src/engine/actions.rs:2164-2258`；`src/store.rs:1923-1935` | 并发/旧页面决策最后写入者胜；状态可来回切换 |
| P2-9 | `events` payload 无 schema 版本；`event_id` 由 `problem_id + seq` 生成 | `src/store.rs:1043` | 未来事件结构变更需兼容旧 payload；`problem_id` 含特殊字符时事件 ID 可能不透明（当前为 UUID 风格） |
| P2-10 | `problems.title` 无更新路径；`target` 初始值不在 messages | `src/engine/actions.rs:821-829`、`1704-1806` | 标题不可改；初始目标无法从消息历史恢复 |
| P2-11 | `max_rounds_per_problem` 是全局配置，不是题目级 stop condition | `src/engine/mod.rs:998-1013`；`src/config.rs` | 无法按题目设置停止条件；V2 `stop_conditions` 需扩展 |
| P2-12 | 无 blob/工作区/快照 GC；`data_dir` 持续增长 | `src/store.rs:2415-2417`；`src/snapshots/mod.rs` | 磁盘占用不可控；旧数据长期保留（也可能被视为审计优点） |

---

## 13. 无法确认的问题

1. **V2 设计稿正文与精确条款**：仓库中不存在设计稿文件；全仓搜索 `project_revisions`/`knowledge_revisions`/`state_changes`/`open_issues`/`task_rationales` 无源码命中。无法确认 V2 对五领域的字段类型、约束、状态机、迁移计划、权限模型的具体要求。
2. **实际运行数据库内容**：本次未读取任何 `baton.db`（仓库根目录无 `baton-data`；用户配置目录未访问）。无法确认现有部署中 `state_json` 与 `knowledge_items` 的实际一致性、是否存在历史回填部分失败、是否存在 retracted 复活数据。
3. **真实模型输出行为**：`docs/ACCEPTANCE.md` 第 25 节记录了一次真实模型 A/B（`state_updates` 100%），但本次未调用外部模型；无法确认生产模型长期是否稳定输出 `state_updates`、是否遵守证据引用规则。
4. **`problem_restarts` 与 `fingerprints.query_json` 的预期用途**：表/列存在但无读写；无法确认是遗留设计还是未来预留。
5. **`Store::candidate_decision` 是否仍有外部调用方**：源码中仅测试调用；无法确认仓库外是否有依赖。
6. **`event_retention` 的实际部署配置**：默认 `None`；无法确认用户环境是否设置了 `BATON_EVENT_RETENTION`，因此无法判断实际事件历史完整度。
7. **数据目录/数据库文件的实际权限**：代码未显式 chmod；无法确认部署环境 umask/目录权限是否限制其他本机用户读取。
8. **SQLite `synchronous=NORMAL` 在断电/OS 崩溃下的最后事务持久性**：SQLite WAL + NORMAL 通常保证一致性但可能丢失最近提交；本次未做故障注入测试。
9. **多进程/网络文件系统下的 `flock` 行为**：代码使用 `flock`，但未测试 NFS/网络盘场景；无法确认跨主机共享数据目录时的互斥性。
10. **`read_evidence` 脱敏覆盖范围**：基于正则的 `privacy::sanitize_text` 无法保证覆盖所有敏感模式；无法确认实际题目材料中的自定义密钥/flag 格式是否全部被脱敏。
11. **`docs/ACCEPTANCE.md:898` 提到的 `slice_text_lines_honours_offset_and_budget` 单测**：本次在 `tests/` 与 `src/executor/tasks.rs` 的测试列表检索中未定位到该测试名；无法确认其实际位置/是否存在。
12. **真实外部服务（Search/Dialogue/Fingerprint/Probe）对状态的影响**：本次只读源码；无法确认真实服务返回内容是否会导致 `state_updates` 证据引用失效或知识污染（代码层面有校验/脱敏，但真实数据未验证）。
13. **V2 是否计划保留 `state_json` 作为兼容视图**：当前代码依赖它；设计稿未在仓库，无法确认 V2 的兼容策略。
14. **`knowledge_items` 是否需要按 `run_id`/`project_revision` 追溯**：当前无字段；无法确认 V2 是否要求从现有 `decision_runs`/`conclusions` 回填这些维度。
15. **`materials.share_allowed` 升级语义是否有意为之**：代码允许重复上传相同内容时把 `share_allowed` 从 0 改为 1（`src/store.rs:1363-1369`）；无法确认产品预期。

---

## 附录 A：关键代码位置索引

| 主题 | 文件:行 | 说明 |
| --- | --- | --- |
| Schema 全部表 | `src/store.rs:19-310` | 19 张表与索引 |
| Store 打开/迁移/回填 | `src/store.rs:953-973`、`448-465`、`807-950` | `Store::open`、列迁移、digest/知识回填 |
| 事务入口 | `src/store.rs:992-1009` | `with_tx` |
| 事件追加/裁剪/读取 | `src/store.rs:1024-1105` | `append_event_tx`、`list_events` |
| 题目创建 | `src/store.rs:1198-1312` | `create_problem` |
| 材料上传 | `src/store.rs:1314-1421` | `add_materials` |
| 知识插入/状态/同步 | `src/store.rs:549-749` | `insert_knowledge_item_tx`、`update_knowledge_status_tx`、`sync_knowledge_from_lists_tx` |
| 知识读取 | `src/store.rs:628-684` | `load_knowledge_items_conn` |
| 证据解析/校验/写入 | `src/store.rs:467-539` | `parse_evidence_ref`、`evidence_ref_exists_tx`、`add_knowledge_evidence_tx` |
| 状态视图 | `src/store.rs:1765-1838` | `load_state_with_record` |
| 候选入库/决策 | `src/store.rs:1900-2114` | `candidate_decision`、`ingest_candidates` |
| 启动恢复 | `src/store.rs:2261-2409` | `boot_recover_attempts` |
| 任务 claim | `src/store.rs:2437-2589` | `claim_next_attempt_excluding` |
| Attempt 收尾 | `src/store.rs:3948-4220` | `finalize_attempt_tx` |
| 缺失材料/冲突/来源派生 | `src/store.rs:3611-3695`、`4490-4539`、`4602-4750` | 读取时派生 |
| 控制动作 | `src/engine/actions.rs:1808-2162` | `control` |
| 消息/目标 | `src/engine/actions.rs:1524-1806` | `post_message`、`update_target` |
| 材料效果 | `src/engine/actions.rs:974-1251` | `apply_material_effects` |
| 候选决策 | `src/engine/actions.rs:2164-2258` | `decide_candidate` |
| 任务重试/快照恢复 | `src/engine/actions.rs:2315-2678` | `retry_task`、`restore_snapshot` |
| 协调器 | `src/engine/mod.rs:869-1091` | `coordinator_tick` |
| 等待/停止转换 | `src/engine/mod.rs:1142-1238` | `transition_to_waiting`、`transition_stopping_to_stopped` |
| 预算调整 | `src/engine/mod.rs:801-863` | `apply_budget_adjustment_parts` |
| 轮次捕获/提交 | `src/engine/rounds.rs:438-732`、`1784-2320` | `run_round`、`commit_round_tx` |
| 知识合并 | `src/engine/rounds.rs:2064-2196` | `state_updates` 与旧版路径 |
| 轮次失败 | `src/engine/rounds.rs:2427-2658` | `handle_round_failure` |
| 计划校验 | `src/workflow/validate.rs:333-531` | `validate_knowledge_input`、`validate_state_updates` |
| 上下文压缩 | `src/workflow/llm.rs:495-504`、`691-701` | knowledge/state 压缩 |
| `read_evidence` | `src/executor/tasks.rs:3048-3382` | 只读证据读取 |
| 快照写入/校验/恢复 | `src/snapshots/mod.rs:330-415`、`765-892`、`989-1243` | 快照完整性 |
| 快照对账 | `src/snapshots/mod.rs:1244-1360` | 启动清理/标记 |
| Observer | `src/observer/mod.rs:95-225` | 扫描/候选事件 |
| HTTP 路由 | `src/http.rs:61-179` | 无认证路由 |
| 安全响应头 | `src/http.rs:182-197` | CSP 等 |
| 配置写入 | `src/config_api.rs:1429-1474` | 原子写入 0600 |
| 工具配置路径 | `src/tools/store.rs:299-307` | `tools.toml`/`ssh_hosts.toml` |
| 模型方案路径 | `src/config_profiles.rs:57-60` | `model_profiles.toml` |
| 数据目录锁 | `src/engine/mod.rs:42-77` | `flock` |
| 脱敏 | `src/privacy.rs` | `sanitize_text` |
| 验收记录 | `docs/ACCEPTANCE.md:742-899` | 第 24–28 节（知识/状态/证据/去重） |

## 附录 B：本次审查未执行的操作

- 未运行 `cargo test`、`cargo clippy`、`cargo fmt`、`cargo run -- --demo`。
- 未启动 Baton 服务、未访问任何外部目标/模型端点。
- 未读取或修改 `~/.config/baton`、任何 `baton.db`、任何用户数据目录。
- 未修改任何源代码、配置或数据库；仅新增本报告文件 `Baton-Current-State-Audit.md`。
