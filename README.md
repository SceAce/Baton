# Baton V1

面向 CTF 参赛者的**本地**协作 Agent：提交题目目标与附件，Workflow 负责决策，Worker 在独立副本上执行明确任务，Observer 独立展示进度与候选 Flag，所有候选由人确认，**不自动提交 Flag**。

> 设计图与早期构想见文末“原始构想”；V1 的当前实现、运行方式与验收记录以本文件及 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md) 为准。

![Baton-v1设计图](./doc/img/Baton-v1.png)

## V1 已实现范围

| 模块 | 实现位置 | 状态 |
|---|---|---|
| **Workflow** | `src/workflow/` | Mock 规划器（M1 离线演示）；OpenAI 兼容 `chat/completions` 真实规划器；严格 JSON 计划校验；每轮独立会话上下文；外部内容不可信声明与二次脱敏 |
| **Executor** | `src/executor/`、`src/snapshots/` | 文本统计、inspect、shell（独立副本、进程组终止、超时/取消、输出上限）、search、fingerprint、dialogue；等待缺件报告；快照先写文件再发布索引、恢复与校验 |
| **Observer** | `src/observer/` | 扫描报告/日志/结构化候选；合并同值来源；事件重放幂等；候选只提醒与待确认，不自动提交 |
| **Probe** | `src/probe/` | 按扩展名与魔数探测文本/ELF/归档/PDF/图片等属性；未知字段保留为未知；题目交互信息 |
| **Fingerprint** | `src/fingerprint/` | 本地关键词知识库（`data/knowledge.jsonl`）确定性匹配；OpenAI 兼容 embedding 适配器；无匹配/未配置/超时/错误分别报告；只发送允许分享且脱敏文本 |
| **Search** | `src/search/` | SearXNG、Tavily、Brave、DuckDuckGo 适配器；摘要 + 原始链接；来源合并；无结果/未配置/超时/错误区分 |
| **Dialogue** | `src/dialogue/` | 小模型整理可分享背景 → 推理模型建议；分步保留失败环节；建议不直接改写事实或创建任务 |
| **本机服务与 WebUI** | `src/http.rs`、`web/` | Axum HTTP/SSE + 纯 HTML/CSS/JS 单页控制台；状态优先加载；SSE 可续传；事件历史过期自动重载；候选通知去重；冲突与共同出处展示 |
| **持久化** | `src/store.rs` | SQLite（bundled）保存状态、任务/尝试/报告/候选/事件/幂等键/快照索引；事务提交后再派发；重启恢复 |

关键行为：

- **原件只读、副本运行**：材料原件按 sha256 存入 `blobs/`，每次 attempt 使用独立工作区与快照；恢复沿用 `task_id`、生成新 `attempt_id`，旧报告只供追溯，迟到报告不会覆盖新结果。
- **一致性与恢复**：同一题目同一时刻只提交一轮决策；状态、任务、已处理报告编号在同一事务提交；模型无效答复不改变上次有效状态；重启将未结束尝试标为 `interrupted`。
- **人工控制**：暂停不启动新任务但接收在途报告；停止取消排队并终止运行中任务；等待、预算/时间上限、明确重试与重做均显式记录。
- **数据保护**：附件、网页、日志、模型回复按不可信文本展示；私有标记、候选样式文本、常见密钥格式在**所有外发内容**中脱敏；原始未授权附件正文不会发送给外部模型/搜索/embedding 服务。
- **候选不自动提交**：Observer 发现候选只生成待确认提醒；确认/排除由人决定；示例/占位候选同样需要人工判断。
- **冲突与来源**：相反的结构化报告结论（如 `answer=left` 与 `answer=right`）并列保留双方依据、任务、报告与适用材料版本，标记 `pending`；同一 URL/知识来源按规范 URL 聚合，独立证据只按模块种类计数，重复转述不重复计数，也不会自动升级为事实。
- **单实例保护**：同一数据目录使用 `flock` 独占锁，第二个进程启动会被拒绝，避免两个协调器同时决策同一题目。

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

不带 `--mock` 时，程序从环境变量加载真实配置；**主模型未配置时不会静默回退到 Mock**，而是保持未配置并在界面/等待原因中明确显示。此时仍可启动服务、创建题目和查看状态，需要模型的轮次会等待/失败并保留已有记录。

`--acceptance` 运行 M1 演示并指向自动化验收套件；M2 与 EC 用例以 `cargo test` 和 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md) 为准。

## 真实服务配置

所有配置均可用 `BATON_*` 环境变量提供；敏感值只从环境读取，不写入仓库。示例：

```sh
# Workflow：OpenAI 兼容 chat/completions
export BATON_WORKFLOW_MODE=real
export BATON_WORKFLOW_BASE_URL=https://your-endpoint.example/v1
export BATON_WORKFLOW_MODEL=your-model
export BATON_WORKFLOW_API_KEY=...            # 也可只放在环境里

# Fingerprint：本地知识库（默认）或 embedding 服务
export BATON_FINGERPRINT_MODE=local          # local | embedding | unconfigured
# export BATON_FINGERPRINT_MODE=embedding
# export BATON_FINGERPRINT_BASE_URL=https://your-endpoint.example/v1
# export BATON_FINGERPRINT_MODEL=embedding-model
# export BATON_FINGERPRINT_API_KEY=...

# Search：searxng | tavily | brave | duckduckgo
export BATON_SEARCH_PROVIDER=searxng
export BATON_SEARCH_BASE_URL=https://searxng.world
# export BATON_SEARCH_API_KEY=...            # 服务需要时

# Dialogue：小模型整理背景 + 推理模型建议（OpenAI 兼容）
export BATON_DIALOGUE_BASE_URL=https://your-endpoint.example/v1
export BATON_DIALOGUE_SMALL_MODEL=small-model
export BATON_DIALOGUE_REASONING_MODEL=reasoning-model
export BATON_DIALOGUE_API_KEY=...

# 可选：本地全局私有标记（也可按题目填写）
export BATON_PRIVATE_MARKERS='内部token,个人路径'

cargo run -- --bind 127.0.0.1:8787 --data-dir ./baton-data
```

常用配置：

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `BATON_BIND` / `--bind` | `127.0.0.1:8787` | 监听地址 |
| `BATON_DATA_DIR` / `--data-dir` | `./baton-data` | 数据目录（SQLite、blobs、工作区、快照） |
| `BATON_WORKFLOW_MODE` | 自动：有 base_url+model 即 real | `real`、`mock`、`unconfigured` |
| `BATON_WORKFLOW_BASE_URL` / `_MODEL` / `_API_KEY` | — | OpenAI 兼容服务；`base_url` 可写到 `/v1` |
| `BATON_WORKFLOW_TIMEOUT_SECS` | `60` | 主模型单次调用超时 |
| `BATON_WORKFLOW_INPUT_COST_PER_1K` / `_OUTPUT_COST_PER_1K` | `0` | 费用估算单价（USD / 1K tokens） |
| `BATON_MOCK_CALL_COST_USD` | `0` | Mock 每次调用模拟费用（用于预算测试/演示） |
| `BATON_FINGERPRINT_MODE` | `local` | `local`、`embedding`、`unconfigured` |
| `BATON_FINGERPRINT_KB` | `data/knowledge.jsonl` | 本地知识库路径 |
| `BATON_FINGERPRINT_MIN_SCORE` / `_MAX_CANDIDATES` | `0.28` / `3` | 本地匹配阈值与候选数 |
| `BATON_SEARCH_PROVIDER` / `_BASE_URL` / `_API_KEY` | 未配置 | 公开搜索；`searxng` 需要 `BASE_URL` |
| `BATON_SEARCH_TIMEOUT_SECS` / `_MAX_RESULTS` | `15` / `6` | 搜索超时与结果数 |
| `BATON_DIALOGUE_BASE_URL` / `_SMALL_MODEL` / `_REASONING_MODEL` / `_API_KEY` | 未配置 | 对话两阶段模型 |
| `BATON_MAX_WORKERS` | `5` | 全局并发 Worker 上限 |
| `BATON_MAX_UPLOAD_BYTES` | `10485760`（10 MiB） | **单次**上传总大小上限 |
| `BATON_MAX_FILES` | `20` | 单次上传文件数上限 |
| `BATON_MAX_TASKS_PER_ROUND` | `20` | 单轮新任务上限 |
| `BATON_MAX_ROUNDS_PER_PROBLEM` | `200` | 单题决策轮次上限 |
| `BATON_EVENT_RETENTION` | `0`（不裁剪） | 保留的最近事件数；>0 时旧事件过期 |
| `BATON_SHELL_TIMEOUT_SECS` | `60` | 单条 shell 任务默认超时 |
| `BATON_OUTPUT_LIMIT_BYTES` | `1048576` | shell 输出捕获上限（超出截断并标注） |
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

1. 打开首页，点击“新建题目”：填写目标、可选附件（多文件，单次总量 ≤ 10 MiB）、私有标记、是否允许附件内容外发、可选费用/时间上限。
2. 题目运行后，左侧列表与顶部显示状态、控制版本、目标修订、候选与任务进度；可暂停、继续、明确重试、停止、重新启动、结束本题、更正目标、补充材料、发送追问（可勾选“明确重做/允许重试此前任务”）。
3. 右侧展示材料与探测器结果、指纹记录、报告结论冲突、全局认知（事实/假设/排除）、共同出处与证据来源、运行/费用/预算、事件流与 SSE 状态。
4. 候选 Flag 卡片展示来源任务、报告、材料版本、日志位置与摘录；必须人工“确认”或“排除”。确认只影响该候选，不自动提交，也不会自动把题目标为已解决；结束题目需显式选择结果。
5. 页面先加载 `ProblemState` 与事件游标，再订阅 SSE；断线后按 `Last-Event-ID`/`after` 补取，历史不足（410 / `reset`）时重新读取状态与未处理提醒；刷新/重连不会重复派发任务。
6. 两个标签页同时操作时，控制请求携带 `expected_control_version`；过期页面会收到 409 `stale_control_version`，界面提示刷新后重试。

## HTTP/SSE 接口概览

| 方法 | 路径 | 说明 |
|---|---|---|
| `GET` | `/api/health`、`/api/capabilities` | 健康检查、能力与上限 |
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

接口错误体统一为 `{"error":{"code":"...","message":"...","details":...}}`；常见码：`invalid_request`、`not_found`、`conflict`/`invalid_state`、`stale_control_version`、`stale_target_revision`、`idempotency_conflict`、`budget_limit_reached`、`history_expired`、`data_dir_in_use`。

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
- **密钥不落盘/不回显**：API key 仅从环境变量读取并放入对应 `Authorization` 请求头；不写入数据库、事件、日志或错误信息。日志仅输出模型名/状态码/耗时等。
- **执行边界**：shell 任务在题目独立工作区的副本中执行，并有超时、取消与输出上限，但**不是操作系统级沙箱**；不要提交来源不明的计划或让不可信模型随意执行本机命令。Workflow 真实模型产生的 shell 任务应经人工审阅；题目目标/附件只应来自可信来源。
- **不自动提交**：候选确认仅记录人的决定，不生成或提交 Flag；结束题目必须明确选择“已确认解决”或“未解决结束”。

## 已知限制与未验证能力

- **真实 LLM / 对话 / embedding 服务未在本环境联调**：本机没有可用 API key、模型端点或本地推理服务，因此 Workflow 真实模型、Dialogue 真实模型、Fingerprint embedding 真实模型与训练后的 0.xB 小模型仅通过本地 mock/离线测试验证，真实服务联调记录为“未运行”。详见 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)。
- **Fingerprint local 模式**是内置的确定性关键词/文本匹配器（读取 `data/knowledge.jsonl`），**不是** 0.xB 神经模型；embedding 适配器已实现并通过 mock 测试，接入真实 embedding 服务后可用 `BATON_FINGERPRINT_MODE=embedding` 启用。
- **公开搜索**仅验证了 SearXNG 适配器对真实实例的一次连通与结果解析；搜索质量、限流与各供应商差异未做系统评测。
- **工作流“按需读取原文”**：出于数据保护，未授权附件正文不会直接进入主模型上下文；外部模型可通过任务（inspect/shell/text_analysis 等）经 Worker 获取经脱敏的报告，再决定下一步。这是对“按需读取原文”的安全化实现取舍。
- **真实 LLM 的提示注入防护是纵深防御**，不是形式化保证；对不可信目标/附件仍应人工复核模型计划与 shell 命令。
- **浏览器验证范围**：使用 Playwright + Chromium 对本地真实服务做了端到端操作与截图验证，并检查了移动端视口；未在 Firefox/Safari 或真机测试。
- **原始计划文档缺失**：仓库仅包含补充版 [Baton-v1-Implementation.md](doc/TaskPlanDocument/Baton-v1-Implementation.md)（EC 边界与验收补充），未包含其引用的原始 Implementation/Plan 文档；实现依据补充文档与 [AGENTS.md](AGENTS.md) 的模块职责/行为约定推断，任务编号映射为推断结果。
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
- 验收记录（M1/M2/EC-01..EC-18、真实联调、未运行项）：[docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)
- 维护记录：`Sat Dec 19 21:23:22 2026 [第一版]` 第一版 Baton。
