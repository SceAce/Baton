# Baton Knowledge Base 现状审计（Knowledge Base V2 设计前置）

> 审计对象：`<repo>` 当前工作区。
> 审计方式：只读检查源码、配置定义、数据库结构、仓库内数据文件与已有测试；未修改业务代码、数据库或配置，未运行赛题、网络探测、模型推理或测试，未调整检索算法。
> 审计日期：2026-12-22。
> 证据标记：`[代码]` 直接源码事实；`[数据]` 仅由仓库内数据文件统计得出；`[记录]` 仓库内已有运行/评测记录或文档记录；`[推断]` 基于代码与数据的推断；`[建议]` 仅为审计判断，不是本次实施内容。
> 说明：本文严格区分“字段存在”与“语义已实现”。未被生产调用、只被测试调用或只出现在 DDL 中的能力，均按实际情况标注。

---

## 0. 核心结论摘要

1. **外部 Knowledge Base 目前是一个文件型、离线构建、全局共享的知识库，不是数据库，也不是独立服务。** 主产物是 `data/knowledge/ctf_kb.jsonl`（512 条），配套 `kb_stats.json`、`sources_lock.json`、`eval_queries.jsonl`、`embeddings.jsonl`、`embeddings.meta.json`。运行时由 `src/fingerprint/` 读取；没有任何运行时写入路径。[代码][数据]
2. **“512 条”仍然准确。** `data/knowledge/ctf_kb.jsonl` 共 512 行、512 个唯一 `id`；来源为 CTF-Wiki 318 条与 ctf-skills 194 条；类别与生成方式统计与 `kb_stats.json`、`data/knowledge/README.md` 一致。[数据]
3. **但运行时默认配置并不指向这 512 条新知识库。** `FingerprintConfig::default()` 仍指向 16 条的 `data/knowledge.jsonl`；`--demo` 与多数测试也使用该旧库。`baton.example.toml` 示例才指向 `data/knowledge/ctf_kb.jsonl`。因此“仓库里有 512 条”与“默认运行使用 512 条”不是同一件事。[代码]
4. **Baton State V2 已落地一批关键结构。** `project_revisions`、`knowledge_revisions`、`knowledge_evidence`（带 revision）、`state_changes`、`migration_anomalies` 已存在；`SCHEMA_VERSION = 1`；迁移在单事务中完成并校验外键；`problems.state_json` 被定义为兼容投影；人类知识核验有 HTTP 入口；历史与五问总览有读接口。[代码][数据]
5. **外部 KB 与 State Knowledge 的“存储边界”清楚，“契约边界”不完整。** 外部 KB 是全局 JSONL，条目 ID 形如 `ctfwiki:...` / `ctfskill:...`；State 知识是每题目 SQLite 表，ID 形如 `kn_...`。两者没有共享 ID、没有外部 KB revision 字段、没有 `kb_id` 到 `knowledge_revisions` 的外键，也没有统一的“来源类型/可信状态”字段。[代码]
6. **现有知识生命周期只在 State 侧部分实现。** 外部 KB 没有 revision、撤回、归档、审核、替代、删除 tombstone；只能通过重跑脚本覆盖文件。State 侧有版本、核验、撤回、替代，但没有“恢复旧版本为当前版本”的 API，也没有“重新激活已撤回知识”的完整流程。[代码]
7. **现有 0.6B 小模型只承担 Embedding 检索，不承担分类、生成或 Rerank。** 模型为 `baton-ctf-qwen3-embedding-0.6b`，基座 `Qwen/Qwen3-Embedding-0.6B`，600,822,784 参数，1024 维，LoRA r=8 已合并；运行方式是本地 OpenAI 兼容 `/v1/embeddings` 服务，`local_model` 模式使用预计算索引。[代码][记录]
8. **模型、索引、知识库的版本链有记录但未被运行时强制校验。** 训练配置、`embeddings.meta.json`、`index_meta.json` 记录知识库 sha256；Rust 只校验索引条目的 `model` 字符串、KB ID 是否存在和向量维度，不校验 KB 内容哈希。`fp_dataset_meta.json` 记录的 KB 哈希与当前 KB/训练配置还不一致。[代码][数据]
9. **最需要 V2 前置处理的风险不是“没有字段”，而是“字段语义被混用”。** 外部 KB 的 `source`、State 的 `confidence`、`verification`、`score`、`material_scope`、`source_revision` 分别表示来源、模型自评、人工裁定、检索相关性、材料适用范围和引用快照版本；代码没有把它们统一成可比较的可信度模型。[代码]
10. **最高风险集中在三条路径：** ① 仅有指纹/来源引用（provenance）的未核验内容可以进入 `problems.state_json.facts` 并以“事实”出现在决策上下文；② 人工核验只要求“同题目、可解析”的证据，不验证证据与知识正文是否对应，也不验证材料范围；③ 外部 KB 引用只保存 `kb_id`，不保存 revision 或内容哈希，KB 原地修改后旧引用无法解析到当时内容。[代码][推断]

---

## 1. 项目当前状态

### 1.1 Git、分支与工作区

| 项目 | 当前值 | 证据 |
| --- | --- | --- |
| 当前分支 | `feat/state-v2` | `git branch --show-current` |
| 当前 commit | `00a6bcb800c21863a159d91bab5c44bd00a53486` | `git rev-parse HEAD` |
| 最近提交 | `feat: 工具路由、模型探测、指纹融合与 Baton State V2`（2026-12-22 15:27:54 +0800） | `git log -1` |
| 主分支 | `master` / `origin/master` 位于 `1d94924` | `git log --oneline --decorate` |
| 未提交修改 | 无，`git status --short` 为空 | `git status --short` |
| 包版本 | `baton 0.1.0` | `Cargo.toml:3` |
| API 版本 | `v1` | `src/types.rs:9` |
| 数据库结构版本 | `SCHEMA_VERSION = 1`，存于 `PRAGMA user_version` | `src/store.rs:563` |
| 外部 KB 统计结构版本 | `schema_version: 1` | `data/knowledge/kb_stats.json:2` |
| 向量索引结构版本 | `index_version: 1` | `data/knowledge/embeddings.meta.json:2` |
| 模型运行名 | `ctf-lora-v1` | `models/fingerprint/qwen3-embedding-0.6b-ctf/training_config.json:2` |

本次审计开始时工作区干净，没有需要保留的未提交改动；本次只新增本报告文件。

### 1.2 技术栈与依赖版本

| 层次 | 实际版本/约束 | 证据 |
| --- | --- | --- |
| Rust edition | 2021 | `Cargo.toml:4` |
| rustc / cargo | 1.99.1（Homebrew，本机工具链） | `rustc --version`、`cargo --version` |
| HTTP/SSE | axum 0.8.9 | `Cargo.toml`；`Cargo.lock` |
| 异步运行时 | tokio 1.54.2，`features = ["full"]` | `Cargo.toml`；`Cargo.lock` |
| SQLite 驱动 | rusqlite 0.44.0，`bundled`；libsqlite3-sys 0.41.0 | `Cargo.toml`；`Cargo.lock` |
| HTTP 客户端 | reqwest 0.12.28，rustls | `Cargo.toml`；`Cargo.lock` |
| 序列化 | serde 1.0.230、serde_json 1.0.157、toml 0.8.23 | `Cargo.lock` |
| 其他关键库 | chrono 0.4.46、uuid 1.29.3、clap 4.6.10、tracing-subscriber 0.3.24、regex 1.13.2 | `Cargo.lock` |
| 系统 sqlite3 CLI | 3.54.0 | `sqlite3 --version`；**这是系统 CLI，不等于 bundled libsqlite3 的精确版本** |
| 模型运行时 | Python 3.12.16、torch 2.16.0+cpu、transformers 5.27.1、peft 0.22.0、CPU | `models/fingerprint/qwen3-embedding-0.6b-ctf/training_config.json:60-70` |

### 1.3 Knowledge Base 相关目录结构

```text
data/
├── knowledge.jsonl                    # 旧 KB，16 条；当前默认配置与 demo/多数测试使用
└── knowledge/
    ├── ctf_kb.jsonl                   # 新 CTF KB，512 条，UTF-8 JSONL
    ├── kb_stats.json                  # 条目/类别/来源/生成方式统计 + 分类概述
    ├── sources_lock.json              # 两个上游仓库的 commit、日期、许可证、覆盖
    ├── eval_queries.jsonl             # 160 条合成评测查询，覆盖 80 个目标条目
    ├── embeddings.jsonl               # 512 行预计算向量，每行 kb_id/model/dim/vector
    ├── embeddings.meta.json           # 索引元数据、KB sha256、逐条文档哈希
    ├── fp_train.jsonl                 # 训练集，6156 行（.gitignore 忽略）
    ├── fp_dev.jsonl                   # dev 集，1354 行（忽略）
    ├── fp_test.jsonl                  # test 集，1352 行（忽略）
    ├── fp_dataset_meta.json           # 数据集切分/负例/泄漏检查（忽略）
    └── README.md                      # 512 条说明、许可证、统计、字段、复现
scripts/
├── knowledge/                         # 抓取、抽取、Qwen4 增强、合并、概述、评测查询
└── fingerprint/                       # 数据集、LoRA 训练、评测、索引、本地嵌入服务
models/fingerprint/                    # 合并模型、LoRA adapter、基座（.gitignore 忽略）
src/
├── fingerprint/                       # 运行时读取 KB/索引/模型；候选生成
├── embedding_service.rs               # 本地嵌入服务子进程生命周期
├── config.rs / config_api.rs          # kb_path、index_path、mode、阈值、fusion
├── engine/actions.rs                  # 初始指纹、上传、目标更新、人工核验
├── engine/rounds.rs                   # 报告指纹、决策上下文、知识提交
├── workflow/                          # state_updates 校验、提示词中的 knowledge 语义
├── store.rs                           # State 知识表、历史、投影、迁移
└── types.rs                           # Fingerprint/Knowledge/State 类型
web/app.js                             # 展示 State 知识、指纹候选、配置 kb_path；无 KB CRUD
docs/KNOWLEDGE_BASE.md                 # 512 条构建说明
```

### 1.4 Baton State V2 当前实施进度

| 对象/能力 | 状态 | 实际实现 | 证据 |
| --- | --- | --- | --- |
| `SCHEMA_VERSION` / `PRAGMA user_version` | 已实现 | 版本 0→1 迁移；高于当前版本只读打开并拒绝写入 | `src/store.rs:563-565`、`3258-3320` |
| 事务化迁移 | 已实现 | DDL、回填、证据重建、外键检查、`user_version` 同一事务；失败回滚 | `src/store.rs:584-704`、`3294-3306` |
| `project_revisions` | 已实现（字段部分使用） | 建表、迁移基线、目标更新写入新 revision、读接口 | `src/store.rs:260-276`、`707-737`、`2483-2560`；`src/engine/actions.rs:1873-1905`；`src/http.rs:822-830` |
| `knowledge_items` | 已实现 | 每题目当前投影；身份、当前 `head_revision` | `src/store.rs:200-216`、`1627-1726`、`2353-2425` |
| `knowledge_revisions` | 已实现 | 正文/性质/核验/生命周期/项目版本/材料范围/前序版本 | `src/store.rs:218-245`、`1439-1491` |
| `knowledge_evidence` | 已实现 | 绑定具体 revision；`source_revision`、`relation`、`material_version_id` | `src/store.rs:247-258`、`1080-1310` |
| `state_changes` | 已实现 | 耐久变更历史；知识/工程/状态/阻塞/候选/材料/共享/任务/报告/迁移 | `src/store.rs:278-303`、`902-1041`；多处 `record_state_change_tx` |
| `problems.state_json` | 部分实现/兼容投影 | 提交轮次与人工核验后重建；但读取路径仍直接读该列，目标更新不重建 | `src/store.rs:2437-2475`；`src/engine/rounds.rs:1630-1634`；`src/engine/actions.rs:1848-1905` |
| `fingerprints` | 已实现（旧结构） | 保存检索候选快照；`query_json` 始终为 `null`；无 KB revision | `src/store.rs:78-92`、`3896-3955` |
| `report_digests` | 已实现 | 报告结构化摘要缓存；`report_id` 主键 | `src/store.rs:160-167`、`2753-2902` |
| 五问总览 | 已实现（部分字段总是缺失） | `what_to_do/what_done/why/why_stopped_here/open_questions` | `src/store.rs:2952-3250`；`src/http.rs:809-812` |
| 人类知识核验 | 已实现 | `verify/dispute/refute`，要求 `expected_revision` 和可解析同题证据 | `src/store.rs:1979-2116`；`src/engine/actions.rs:2609-2720`；`src/http.rs:163-165`、`757-768` |
| `open_issues` | 尚未实现 | 设计稿明确暂缓建表；总览从 `state_changes.blocker_*` 派生 | `Baton-State-V2-Design.md:20-21`；`src/store.rs:2908-2935` |
| `task_rationales` | 尚未实现 | 设计稿明确暂缓；理由只在 `conclusions` / `decision_runs.plan_json` 间接可见 | `Baton-State-V2-Design.md:20-21`；`src/store.rs:3060-3080` |
| `migration_anomalies` | 已实现 | 保存旧 `knowledge_evidence` 的孤儿引用，不静默丢弃 | `src/store.rs:305-313`、`668-692` |
| `problem_restarts` | 仅定义未使用 | 表存在，全仓无读写调用 | `src/store.rs:394-397` |
| `fingerprints.query_json` | 仅定义未使用 | 每次写入 `Value::Null.to_string()` | `src/store.rs:3910`、`3947` |
| `state_changes.event_seq` | 仅定义未使用 | `StateChangeInput::new` 置 `None`，无调用方赋值 | `src/store.rs:917`、`945`、`975-1001` |
| `knowledge_evidence.relation='context'` | 仅定义未使用 | CHECK 允许，但没有任何写入路径产生 `context` | `src/store.rs:254`、`1165-1176`、`2042-2049` |
| 知识 revision/evidence 历史 API | 部分实现 | Store 有读方法，HTTP 未暴露 | `src/store.rs:4245-4333`；`src/http.rs:137-181` |
| 旧版兼容写入 | 仍存在 | `state_updates` 缺失时走 legacy 列表 add-only；`problems.state_json` 仍被读取 | `src/engine/rounds.rs:2065-2138`；`src/store.rs:2319-2351` |

### 1.5 与上一份 `Baton-Current-State-Audit.md` 相比的变化

上一份审计基于 `master` 的 `1d94924`，记录了 42 个已跟踪修改与 6 个未跟踪文件，且未审计 Knowledge Base/0.6B 模型。本次基于 `feat/state-v2` 的 `00a6bcb`，工作区干净，改动了 55 个文件，新增 15,447 行、删除 726 行（`git diff --stat 1d94924..HEAD`）。

| 项目 | 上次审计（1d94924） | 本次（00a6bcb） | 变化性质 |
| --- | --- | --- | --- |
| State V2 表 | `project_revisions`、`knowledge_revisions`、`state_changes` 均不存在 | 三表均已存在并有迁移/写入/读取 | 新增实现 |
| Schema 版本 | 无 `user_version`，建表/回填不在事务 | `user_version=1`，迁移单事务、外键检查、失败回滚 | 新增实现 |
| 知识证据 | 单表 `knowledge_evidence`，无 revision/relation | 绑定 `knowledge_revision`，有 `source_revision/relation/material_version_id` | 结构升级 |
| 人工核验 | 无 | `POST /api/problems/{id}/knowledge/{kid}/verification` | 新增实现 |
| 耐久历史 | 无 `state_changes`，仅可裁剪 `events` | `state_changes` + `/history` | 新增实现 |
| 五问总览 | 无 | `/overview` | 新增实现 |
| 目标修订 | 仅 `problems.target_revision` + 消息/事件 | `project_revisions` + 版本前置条件 + 历史 | 新增实现 |
| 本机访问边界 | 无 Host/Origin 校验 | 仅回环 Host；跨站写请求拒绝 | 新增实现 |
| 知识默认值/投影 | `state_json` 与知识表双路径 | 仍保留双路径，但 `state_json` 被定义为投影 | 部分收敛 |
| `open_issues` / `task_rationales` | 不存在 | 仍不存在，设计稿明确暂缓 | 未变化 |
| `fingerprints.query_json` | 始终 null | 仍始终 null | 未变化 |
| `problem_restarts` | 未使用 | 仍未使用 | 未变化 |
| 512 条 KB / 0.6B 模型 | 上次未审计 | 本次专项审计 | 新增审计范围 |

结论：**上次审计指出的“无版本化知识、无耐久历史、无人工核验、迁移非事务”四项，在当前提交中已有实质实现；但“`state_json` 双路径”“旧版兼容写入”“未使用字段”仍然存在。**

### 1.6 已实现/部分实现/仅定义/尚未实现/无法确认总表

| 分类 | 内容 |
| --- | --- |
| 已实现并有生产调用 | 外部 KB 读取（local/embedding/local_model）、指纹候选写入、State 知识表、知识版本、人工核验、`state_changes`、迁移事务、五问总览、项目修订 |
| 部分实现 | `project_revisions` 的完整定义字段（scope/constraints/acceptance/stop/flag 只复制旧值，无写入 API）；`state_json` 投影（目标更新不重建）；知识历史（Store 有读方法、无 HTTP）；证据 relation（`context` 不可达）；模型/索引版本校验（只校验 model/ID/维度） |
| 仅定义未使用 | `fingerprints.query_json`、`state_changes.event_seq`、`knowledge_evidence.relation='context'`、`problem_restarts`、`knowledge_revisions.nature` 的 `observation/conclusion` 值 |
| 尚未实现 | 外部 KB revision/lifecycle/审核/撤回/归档/删除 tombstone；KB 导入导出 API；KB 与 State 的结构化引用；跨工程内部知识发布；知识恢复/重新激活；全局 KB 治理审计 |
| 无法确认 | 真实模型服务是否可用、真实训练数据与当前 KB 的内容一致性、真实数据库内容与历史引用、许可证法律效果、生产部署是否使用不同 KB/模型 |

---

## 2. Knowledge Base 总体架构

### 2.1 组成模块与职责

| 组件 | 路径 | 职责 | 是否运行时 |
| --- | --- | --- | --- |
| 外部 KB 数据 | `data/knowledge/ctf_kb.jsonl`、`data/knowledge.jsonl` | 提供条目正文、摘要、关键词、来源 URL | 是（由 FingerprintService 读取） |
| KB 构建管线 | `scripts/knowledge/fetch_sources.py`、`extract_candidates.py`、`qwen_enrich.py`、`build_kb.py`、`build_overviews.py`、`build_eval_queries.py` | 抓取公开仓库、抽取、模型增强、脱敏、去重、统计、概述、评测查询 | 否（离线） |
| 数据集/训练/评测 | `scripts/fingerprint/prepare_dataset.py`、`train_embedding.py`、`evaluate.py`、`merge_lora.py` | 生成合成查询、LoRA 训练、评测、合并 adapter | 否（离线） |
| 向量索引构建 | `scripts/fingerprint/build_index.py` | 用合并模型编码 KB，写 `embeddings.jsonl` + meta | 否（离线） |
| 本地嵌入服务 | `scripts/fingerprint/serve_embeddings.py`、`src/embedding_service.rs` | 本地 OpenAI 兼容 `/v1/embeddings`，loopback；可自动拉起/停止子进程 | 是（仅在 `local_model`） |
| 运行时检索 | `src/fingerprint/{mod,local,embedding,local_model,fusion}.rs` | 本地关键词、远程 embedding、本地模型 + 预计算索引、RRF 融合 | 是 |
| 配置 | `src/config.rs`、`src/config_api.rs`、`baton.example.toml` | `mode`、`kb_path`、`index_path`、`model`、`base_url`、阈值、候选数、fusion | 是 |
| 指纹使用方 | `src/engine/actions.rs`、`src/engine/rounds.rs`、`src/executor/tasks.rs` | 初始/任务/报告指纹；候选进入 State/上下文 | 是 |
| State 知识 | `src/store.rs`、`src/types.rs`、`src/engine/rounds.rs` | 每题目知识身份/版本/证据/历史/投影 | 是 |
| 展示 | `web/app.js`、`web/index.html` | 展示 State 知识、指纹候选、配置字段；无 KB CRUD | 是 |

### 2.2 读取权限与写入权限

| 组件 | 读取外部 KB | 写入外部 KB | 读取 State 知识 | 写入 State 知识 |
| --- | --- | --- | --- | --- |
| `FingerprintService`（local/embedding/local_model/fusion） | 是 | 否 | 否 | 否 |
| `src/embedding_service.rs` | 间接（启动服务，不解析 KB） | 否 | 否 | 否 |
| `scripts/knowledge/*` | 是（源文档/缓存） | 是（离线重建） | 否 | 否 |
| `scripts/fingerprint/build_index.py` | 是 | 是（写索引，不改 KB） | 否 | 否 |
| `scripts/fingerprint/serve_embeddings.py` | 否（只接收文本） | 否 | 否 | 否 |
| Workflow | 间接（`DecisionContext.fingerprints/sources`） | 否 | 是（通过上下文） | 是（`state_updates` 提议） |
| Executor | 间接（调用 FingerprintService） | 否 | 间接（报告/证据） | 否（不直接写知识表） |
| Observer | 否 | 否 | 否 | 否 |
| Store/Engine | 否 | 否 | 是 | 是 |
| Config API | 否（只改路径/参数） | 否 | 否 | 否 |
| WebUI | 间接（显示候选/知识） | 否 | 是（显示） | 通过 API（人工核验） |
| 任意本机进程 | 可直接读文件 | 可直接改文件 | 通过无认证 HTTP | 通过无认证 HTTP/直接 SQLite |

**关键事实**：外部 KB 没有任何运行时写入口；`rg` 只在配置、测试、demo、fingerprint 模块中找到 `kb_path`/`ctf_kb`，没有任何 `INSERT/UPDATE` 外部 KB 的代码路径。State 知识表也没有 `kb_id` 列或外键。[代码]

### 2.3 独立组件还是嵌入式组件

- **数据上是独立文件**：`data/knowledge/ctf_kb.jsonl` 与 `baton.db` 分离；不存在指向 KB 的 SQLite 表。[代码]
- **运行上是进程内库**：`FingerprintService` 在进程内解析 JSONL 并缓存，不是独立服务；没有 KB 守护进程/端口。[代码]
- **默认 KB 有编译期内嵌副本**：`EMBEDDED_KB = include_str!("../../data/knowledge.jsonl")`，当配置路径正好是默认 `data/knowledge.jsonl` 且文件缺失时使用内嵌 16 条。[代码 `src/fingerprint/local.rs:30-34`、`113-136`]
- **512 条新 KB 没有内嵌副本**：自定义路径缺失时直接报错，不会回退到 16 条或空结果。[代码 `src/fingerprint/local.rs:119-134`]
- **模型是独立子进程**：`local_model` 模式下，`src/embedding_service.rs` 可在 loopback 端点不可达时启动 `serve_embeddings.py`，退出时终止子进程。[代码 `src/embedding_service.rs:30-41`、`228-255`]

### 2.4 不同工程是否共享同一份知识库

- **外部 KB：是。** `FingerprintConfig` 是全局配置，`FingerprintService` 是 `AppState` 单例；所有题目使用同一个 `kb_path`、`index_path`、`model`。没有 per-problem KB。[代码 `src/engine/mod.rs:305-309`；`src/config.rs:137-190`]
- **State 知识：否。** `knowledge_items`、`knowledge_revisions`、`knowledge_evidence` 都以 `problem_id` 为键/过滤条件；跨题目证据会被拒绝。[代码 `src/store.rs:200-258`、`1080-1180`；测试 `src/store.rs:8454-8506`]
- **没有“内部知识”从某工程进入全局 KB 的路径。** KB 构建脚本只读取两个公开 GitHub 仓库；没有读取 `baton.db` 或工程报告的代码。[代码]

### 2.5 初始化、加载、更新与关闭

| 阶段 | 行为 | 证据 |
| --- | --- | --- |
| 启动 | 不预加载 KB；`FingerprintService::new/with_router` 只创建空缓存；若 `local_model` 且 loopback 且 `auto_start=true`，尝试启动嵌入服务子进程 | `src/fingerprint/mod.rs:168-205`；`src/engine/mod.rs:305-309`、`481-517` |
| 首次匹配/测试 | 按配置路径读取整个 JSONL，严格解析每一非空行；缓存为 `(PathBuf, Arc<Vec<KbEntry>>)` | `src/fingerprint/local.rs:75-114`、`139-233` |
| 索引加载 | `local_model` 首次使用或路径变化时读取整个 `embeddings.jsonl`；校验 JSONL、重复 `kb_id`、空向量、维度一致 | `src/fingerprint/local_model.rs:47-155` |
| 热更新 | Config API 修改 `fingerprint` 后 `reconfigure`，清空 KB/索引缓存；不做文件监听 | `src/config_api.rs:849-908`、`1495-1500`；`src/fingerprint/mod.rs:176-180` |
| 文件原地替换 | 若路径不变，缓存不会失效；必须 reconfigure 或重启 | `src/fingerprint/local.rs:99-114`；`src/fingerprint/local_model.rs:129-155` |
| 关闭 | 无 KB 写回；`AppState::shutdown` 终止自动拉起的嵌入服务子进程并释放数据目录锁 | `src/engine/mod.rs:440-455` |
| 失败 | 全文件解析失败即该次匹配失败；不会跳过坏行；不会自动降级到其他后端 | `src/fingerprint/local.rs:139-233`；`src/fingerprint/mod.rs:350-470` |

### 2.6 知识库不可用时的错误处理

| 场景 | local | embedding | local_model | Workflow/Executor/UI |
| --- | --- | --- | --- | --- |
| 默认 `data/knowledge.jsonl` 缺失 | 使用编译期内嵌 16 条 | 同左（先加载 KB 再决定是否请求） | 同左 | 正常 |
| 自定义 `kb_path` 缺失 | `Error`，不请求网络 | `Error`，不请求网络 | `Error`，不请求网络 | 指纹状态/错误进入 State；轮次继续 |
| JSONL 坏行/字段缺失/重复 ID | `Error`，指明行号 | 同左 | 同左 | 同上 |
| 索引缺失/坏 JSONL/重复 ID/空向量/维度不一致 | 不适用 | 不适用 | `Error`，不请求嵌入服务 | 同上 |
| 索引引用不存在的 KB ID | 不适用 | 不适用 | `Error` | 同上 |
| 嵌入服务不可达/超时/HTTP 错误 | 不适用 | `Error`/`Timeout` | `Error`/`Timeout`；fusion 不执行 | 指纹状态/错误进入 State；轮次继续 |
| 配置测试 `POST /api/config/test` target=fingerprint | 返回加载条数或错误 | 返回连接/维度错误 | 返回索引/模型/连接错误 | API 返回错误信息 |
| fusion 开启但语义调用失败 | 不适用 | 不回退到纯关键词 | 不回退到纯关键词 | 保留失败结果 |
| 自动拉起嵌入服务失败 | 不适用 | 不适用 | 记录 warn；后续指纹请求报连接错误 | 服务仍可启动，其他模块不受影响 |

**结论**：错误处理是“显式失败、不静默降级”。这符合指纹模块文档，但也意味着 `local_model` 模式下模型服务不可用时，关键词通道不会单独接管（fusion 只在语义成功后合并）。[代码 `src/fingerprint/mod.rs:350-470`、`527-585`]

### 2.7 Mermaid 数据关系图

```mermaid
flowchart TB
    subgraph OFFLINE["离线构建（仓库脚本，非运行时）"]
        WIKI["CTF-Wiki @ 197f49fa<br/>318 条"] --> FETCH["fetch_sources.py"]
        SKILL["ljagiello/ctf-skills @ 2454bf23<br/>194 条"] --> FETCH
        FETCH --> CAND["~/.cache/baton/knowledge-work/candidates.jsonl<br/>（仓库外，当前不可见）"]
        CAND --> ENRICH["qwen_enrich.py<br/>本地 Qwen4-35B 摘要/分类/关键词/指纹"]
        ENRICH --> BUILD["build_kb.py<br/>脱敏/去重/校验/统计"]
        BUILD --> KB["data/knowledge/ctf_kb.jsonl<br/>512 条"]
        BUILD --> META["kb_stats.json / sources_lock.json / README.md"]
        KB --> IDXBUILD["build_index.py<br/>0.6B embedding"]
        IDXBUILD --> IDX["data/knowledge/embeddings.jsonl<br/>512 × 1024"]
        IDXBUILD --> IDXMETA["embeddings.meta.json"]
        KB --> EVAL["eval_queries.jsonl / fp_train/dev/test"]
    end

    subgraph RUNTIME["运行时（单一 Baton 进程）"]
        CONFIG["FingerprintConfig<br/>mode / kb_path / index_path / model / fusion"] --> FP["FingerprintService<br/>src/fingerprint/"]
        KB --> FP
        IDX --> FP
        MODEL["models/fingerprint/qwen3-embedding-0.6b-ctf<br/>（.gitignore 忽略）"] --> SERVE["serve_embeddings.py<br/>127.0.0.1:8090"]
        SERVE --> FP
        FP --> FPR["fingerprints.candidates_json<br/>kb_id + title + source + excerpt + score"]
        FPR --> CTX["DecisionContext.fingerprints/sources"]
        CTX --> WF["Workflow 主模型"]
        WF --> KN["knowledge_items / knowledge_revisions / knowledge_evidence"]
        KN --> PROJ["problems.state_json（兼容投影）"]
        FPR --> UI["WebUI 指纹候选"]
        KN --> UI
        KN --> SC["state_changes"]
    end

    subgraph STATE["State SQLite（每题目）"]
        KN
        SC
        PROJ
        PROJ --> P["problems.target_revision / target"]
    end

    KB -. "只读，无运行时写回" .-> STATE
```

图中虚线表示：外部 KB 不会写入 State；State 知识也不会写回外部 KB。两条链路目前只通过“模型看到指纹摘要后自行提议知识”间接相连。[代码][推断]

---

## 3. 现有知识存储结构（重点）

### 3.1 存储清单

| 类型 | 路径 | 规模/格式 | 是否跟踪 | 说明 |
| --- | --- | --- | --- | --- |
| 旧 KB | `data/knowledge.jsonl` | 16 行，JSONL | 是 | 默认配置、demo、多数测试使用；编译期内嵌 |
| 新 KB | `data/knowledge/ctf_kb.jsonl` | 512 行，JSONL | 是 | 512 条新知识库主产物 |
| KB 统计 | `data/knowledge/kb_stats.json` | JSON，含分类概述 | 是 | 条目总数、类别、语言、来源、生成方式、覆盖 |
| 来源锁 | `data/knowledge/sources_lock.json` | JSON | 是 | 两个仓库的 commit/日期/许可证/稀疏规则/覆盖 |
| 评测查询 | `data/knowledge/eval_queries.jsonl` | 160 行，JSONL | 是 | 80 个目标 × 2 查询；dev/test 按目标划分 |
| 向量索引 | `data/knowledge/embeddings.jsonl` | 512 行，每行 1024 维 | 是 | `kb_id/model/dim/vector` |
| 索引元数据 | `data/knowledge/embeddings.meta.json` | JSON | 是 | 模型、维度、KB sha256、逐条文档哈希、索引 sha256 |
| 训练/评测集 | `data/knowledge/fp_train.jsonl`、`fp_dev.jsonl`、`fp_test.jsonl` | 6156/1354/1352 行 | 否 | `.gitignore` 忽略 |
| 数据集元数据 | `data/knowledge/fp_dataset_meta.json` | JSON | 否 | 切分、负例、泄漏检查 |
| 模型 | `models/fingerprint/*` | 合并模型约 1.2 GB；adapter 约 19 MB；base 约 1.1 GB | 否 | `.gitignore` 忽略 |
| 训练/评测记录 | `scripts/fingerprint/results/*` | JSONL/JSON/Markdown | 是 | 训练日志、配置、指标、报告、索引元数据副本 |
| KB 说明 | `data/knowledge/README.md`、`docs/KNOWLEDGE_BASE.md`、`scripts/knowledge/README.md` | Markdown | 是 | 数据说明/构建说明/复现 |
| 原始文档缓存 | `~/.cache/baton/knowledge-sources/`、`~/.cache/baton/knowledge-work/` | 仓库外 | 否 | 构建时 sparse checkout/检查点；本机当前不存在 |
| 配置文件 | `baton.example.toml`、`~/.config/baton/config.toml`、`model_profiles.toml` | TOML | 示例跟踪，实际不跟踪 | `kb_path/index_path/mode/fusion` 等 |
| 数据库 | `baton-data/baton.db` | SQLite | 否 | State 数据；**不是外部 KB 的存储** |

### 3.2 数据库表清单

**外部 KB 本身不涉及任何 SQLite 表。** 下列表是 State 侧与“知识”语义相关的表；它们与 `ctf_kb.jsonl` 没有外键或 ID 关联。[代码]

当前 `SCHEMA` 定义 23 张表（`src/store.rs:19-397`）：

| # | 表名 | 与知识的关系 | 说明 |
| --- | --- | --- | --- |
| 1 | `problems` | 容器/兼容投影 | 题目主记录；`state_json` 为兼容投影；`target_revision` 是当前工程版本 |
| 2 | `materials` | 项目原始证据 | 每题目材料版本；可被 `knowledge_evidence(kind=material)` 引用 |
| 3 | `material_uploads` | 无 | 上传幂等台账 |
| 4 | `fingerprints` | 外部 KB 的唯一持久化落点 | 候选快照含 `kb_id/title/source/excerpt/score`，无 revision |
| 5 | `tasks` | 证据目标 | 可被 `knowledge_evidence(kind=task)` 引用 |
| 6 | `task_attempts` | 证据目标 | 报告/快照/材料版本 |
| 7 | `reports` | 证据目标 | 可被 `knowledge_evidence(kind=report)` 引用 |
| 8 | `report_digests` | 派生缓存 | 报告摘要；`report_id` 主键 |
| 9 | `messages` | 证据目标 | 可被 `knowledge_evidence(kind=message)` 引用 |
| 10 | `conclusions` | 判断记录 | 每轮结论/事实快照/证据 |
| 11 | `knowledge_items` | 知识身份/当前投影 | 每题目；`head_revision` 指向当前 revision |
| 12 | `knowledge_revisions` | 知识正文版本 | 不可变正文 + 核验/生命周期/项目版本/材料范围 |
| 13 | `knowledge_evidence` | 版本化证据引用 | 绑定具体 revision；无 `evidence_id` 外键 |
| 14 | `project_revisions` | 工程定义版本 | `problems.target_revision` 的权威版本记录 |
| 15 | `state_changes` | 耐久变更历史 | 题目内 `change_seq` 单调；独立于可裁剪 `events` |
| 16 | `migration_anomalies` | 迁移异常 | 保存旧证据孤儿引用 |
| 17 | `decision_runs` | 决策审计 | 每轮输入/计划/用量/错误 |
| 18 | `candidates` | 候选/人工判断 | 疑似 Flag 候选 |
| 19 | `candidate_events` | 候选幂等 | 事件去重 |
| 20 | `snapshots` | 快照索引 | 文件在磁盘 |
| 21 | `events` | 通知日志 | 可被 `event_retention` 裁剪 |
| 22 | `idempotency_requests` | 幂等台账 | 控制/核验等 |
| 23 | `problem_restarts` | 无 | 仅定义，未使用 |

### 3.3 核心 DDL、主键、外键与唯一约束

以下核心知识表 DDL 与 `src/store.rs` 的 `SCHEMA` 逐字对应；`problems` 仅摘录与知识相关的列（用 `...` 省略无关列）。[代码]

#### 3.3.1 `problems` 中与知识相关的列

```sql
CREATE TABLE IF NOT EXISTS problems (
  id TEXT PRIMARY KEY,
  ...
  state_json TEXT NOT NULL DEFAULT '{"facts":[],"assumptions":[],"excluded":[]}',
  target_revision INTEGER NOT NULL DEFAULT 1,
  input_revision INTEGER NOT NULL DEFAULT 1,
  decided_revision INTEGER NOT NULL DEFAULT 0,
  ...
);
```

- 主键：`id`。
- `state_json` 无 CHECK、无独立版本；是兼容投影列。
- `target_revision` 是当前工程版本，也是 `project_revisions.revision` 的指针。[代码 `src/store.rs:22-50`、`src/engine/actions.rs:1848-1905`]

#### 3.3.2 `knowledge_items`

```sql
CREATE TABLE IF NOT EXISTS knowledge_items (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active',
  confidence TEXT NOT NULL DEFAULT 'medium',
  verify_by TEXT,
  created_round INTEGER,
  updated_round INTEGER,
  supersedes TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  head_revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_knowledge_problem
  ON knowledge_items(problem_id, status, kind);
CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_items_problem_id
  ON knowledge_items(problem_id, id);
```

- 主键：`id`。
- 外键：`problem_id -> problems(id) ON DELETE CASCADE`。
- 唯一约束：`(problem_id, id)` 唯一索引（供 `knowledge_revisions` 复合外键使用）。
- `kind`、`status`、`confidence` **没有 CHECK**；合法值靠应用层。[代码 `src/store.rs:200-216`]

#### 3.3.3 `knowledge_revisions`

```sql
CREATE TABLE IF NOT EXISTS knowledge_revisions (
  problem_id TEXT NOT NULL,
  knowledge_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  kind TEXT NOT NULL,
  nature TEXT NOT NULL DEFAULT 'claim'
    CHECK(nature IN ('observation','claim','assumption','conclusion','exclusion')),
  verification TEXT NOT NULL DEFAULT 'unverified'
    CHECK(verification IN ('unverified','verified','disputed','refuted')),
  lifecycle TEXT NOT NULL DEFAULT 'active'
    CHECK(lifecycle IN ('active','superseded','retracted')),
  text TEXT NOT NULL,
  confidence TEXT NOT NULL DEFAULT 'medium',
  verify_by TEXT,
  project_revision INTEGER NOT NULL DEFAULT 1,
  material_scope_json TEXT NOT NULL DEFAULT '{"kind":"unknown"}',
  previous_revision INTEGER,
  supersedes_knowledge_id TEXT,
  supersedes_revision INTEGER,
  superseded_by_knowledge_id TEXT,
  superseded_by_revision INTEGER,
  reason TEXT,
  actor_type TEXT NOT NULL DEFAULT 'model',
  actor_id TEXT NOT NULL DEFAULT 'workflow',
  round INTEGER,
  run_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (problem_id, knowledge_id, revision),
  FOREIGN KEY(problem_id, knowledge_id)
    REFERENCES knowledge_items(problem_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_knowledge_revisions_item
  ON knowledge_revisions(problem_id, knowledge_id, revision);
```

- 主键：`(problem_id, knowledge_id, revision)`。
- 外键：指向 `knowledge_items(problem_id, id)`，级联删除。
- `nature`、`verification`、`lifecycle` 有 CHECK；`kind`、`confidence` 没有 CHECK。
- 没有触发器阻止 UPDATE；不可变性靠应用层。[代码 `src/store.rs:218-245`]

#### 3.3.4 `knowledge_evidence`

```sql
CREATE TABLE IF NOT EXISTS knowledge_evidence (
  problem_id TEXT NOT NULL,
  knowledge_id TEXT NOT NULL,
  knowledge_revision INTEGER NOT NULL,
  evidence_kind TEXT NOT NULL,
  evidence_id TEXT NOT NULL,
  source_revision TEXT NOT NULL DEFAULT 'unknown',
  relation TEXT NOT NULL DEFAULT 'provenance'
    CHECK(relation IN ('supports','contradicts','context','provenance')),
  material_version_id TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (
    problem_id, knowledge_id, knowledge_revision,
    evidence_kind, evidence_id, source_revision, relation
  ),
  FOREIGN KEY(problem_id, knowledge_id, knowledge_revision)
    REFERENCES knowledge_revisions(problem_id, knowledge_id, revision)
    ON DELETE CASCADE
);
```

- 主键包含 `relation`，因此同一 evidence 在同一 revision 下可同时存在 `supports` 与 `contradicts`。
- `evidence_id` 是多态引用，**没有外键**；跨题目校验只在解析时做。
- `material_version_id` 在 material 证据下写入的是 `materials.id`，不是 `vN:sha256` 版本字符串；后者在 `source_revision`。[代码 `src/store.rs:247-258`、`1088-1102`、`1216-1242`]

#### 3.3.5 `project_revisions`

```sql
CREATE TABLE IF NOT EXISTS project_revisions (
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  title TEXT NOT NULL,
  objective TEXT NOT NULL,
  scope_json TEXT NOT NULL DEFAULT '{}',
  constraints_json TEXT NOT NULL DEFAULT '[]',
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  stop_conditions_json TEXT NOT NULL DEFAULT '[]',
  flag_format TEXT,
  previous_revision INTEGER,
  created_at TEXT NOT NULL,
  actor_type TEXT NOT NULL DEFAULT 'user',
  actor_id TEXT NOT NULL DEFAULT 'local',
  reason TEXT,
  PRIMARY KEY(problem_id, revision)
);
```

- 主键：`(problem_id, revision)`。
- 外键：`problem_id -> problems(id) ON DELETE CASCADE`。
- 无额外索引；无 CHECK。
- 首次写入由 `backfill_project_revisions` 或 `create_problem` 产生；`update_target` 只写 `title/objective`，其余字段从上一版复制或为默认空值。[代码 `src/store.rs:260-276`、`707-737`、`2483-2560`；`src/engine/actions.rs:1873-1885`]

#### 3.3.6 `state_changes`

```sql
CREATE TABLE IF NOT EXISTS state_changes (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  change_seq INTEGER NOT NULL,
  change_set_id TEXT NOT NULL,
  at TEXT NOT NULL,
  actor_type TEXT NOT NULL,
  actor_id TEXT NOT NULL,
  component TEXT NOT NULL,
  entity_type TEXT NOT NULL,
  entity_id TEXT NOT NULL,
  change_type TEXT NOT NULL,
  before_ref TEXT,
  after_ref TEXT,
  reason_code TEXT,
  reason TEXT,
  evidence_refs_json TEXT NOT NULL DEFAULT '[]',
  request_id TEXT,
  run_id TEXT,
  format_version INTEGER NOT NULL DEFAULT 1,
  event_seq INTEGER,
  migration_batch TEXT,
  UNIQUE(problem_id, change_seq)
);
CREATE INDEX IF NOT EXISTS idx_state_changes_entity
  ON state_changes(problem_id, entity_type, entity_id, change_seq);
CREATE INDEX IF NOT EXISTS idx_state_changes_set
  ON state_changes(problem_id, change_set_id);
```

- 主键：`id`。
- 唯一约束：`(problem_id, change_seq)`。
- 外键：`problem_id -> problems(id) ON DELETE CASCADE`。
- `event_seq` 可空且当前从不赋值；`format_version` 固定写入 1。[代码 `src/store.rs:278-303`、`975-1001`]

#### 3.3.7 `fingerprints`

```sql
CREATE TABLE IF NOT EXISTS fingerprints (
  id TEXT PRIMARY KEY,
  problem_id TEXT NOT NULL REFERENCES problems(id) ON DELETE CASCADE,
  material_id TEXT,
  kind TEXT NOT NULL,
  task_id TEXT,
  attempt_id TEXT,
  status TEXT NOT NULL,
  backend TEXT NOT NULL,
  candidates_json TEXT NOT NULL DEFAULT '[]',
  error TEXT,
  query_json TEXT,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_fingerprints_problem ON fingerprints(problem_id);
```

- 主键：`id`。
- 外键：仅 `problem_id`；`material_id/task_id/attempt_id` 无外键。
- 无唯一约束；报告指纹去重靠应用层 `add_report_fingerprint_if_absent` 的 `(problem_id, kind='report', attempt_id)` 查询。[代码 `src/store.rs:78-92`、`3924-3955`]
- `query_json` 始终写 `null`。[代码 `src/store.rs:3910`、`3947`]

#### 3.3.8 `report_digests`

```sql
CREATE TABLE IF NOT EXISTS report_digests (
  report_id TEXT PRIMARY KEY REFERENCES reports(id) ON DELETE CASCADE,
  problem_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  digest_json TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_report_digests_problem
  ON report_digests(problem_id);
```

- 主键：`report_id`。
- 外键：`report_id -> reports(id) ON DELETE CASCADE`。
- 派生缓存；权威来源是 `reports`。[代码 `src/store.rs:160-167`、`2753-2902`]

### 3.4 Rust 核心 struct / enum

#### 3.4.1 外部 KB 条目

```rust
// src/fingerprint/local.rs:44-52
pub(super) struct KbEntry {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub source: String,
    pub keywords: Vec<String>,
    pub excerpt: String,
    /// Lowercased, underscore/whitespace-normalized keywords used for matching.
    normalized_keywords: Vec<String>,
}

// src/fingerprint/local.rs:56-64
#[derive(serde::Deserialize)]
struct RawKbEntry {
    id: String,
    title: String,
    #[serde(default)]
    summary: String,
    source: String,
    keywords: Vec<String>,
    #[serde(default)]
    excerpt: String,
}
```

**重要事实**：`RawKbEntry` 只反序列化 `id/title/summary/source/keywords/excerpt` 六个字段；`sources/source_repo/source_path/source_commit/license/generated_by/updated_at/category/language/tags/commands/fingerprints/highlights` 全部被丢弃，不参与运行时匹配、展示或治理。[代码 `src/fingerprint/local.rs:56-64`、`139-233`]

#### 3.4.2 指纹配置与后端

```rust
// src/config.rs:108-115
pub enum FingerprintMode {
    Local,
    Embedding,
    LocalModel,
    Unconfigured,
}

// src/config.rs:137-161
pub struct FingerprintConfig {
    pub mode: FingerprintMode,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub model: Option<String>,
    pub timeout_secs: u64,
    pub kb_path: PathBuf,
    /// Precomputed embedding index used by `local_model` mode.
    pub index_path: Option<PathBuf>,
    pub min_score: f64,
    pub max_candidates: usize,
    pub fusion: bool,
}
```

默认值：`mode=Local`、`kb_path="data/knowledge.jsonl"`、`index_path=None`、`min_score=0.28`、`max_candidates=3`、`fusion=false`、`timeout_secs=30`。[代码 `src/config.rs:173-186`]

#### 3.4.3 指纹候选/结果

```rust
// src/types.rs:337-348
pub struct FingerprintCandidate {
    pub kb_id: String,
    pub title: String,
    pub score: f64,
    pub source: String,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_version_id: Option<String>,
    #[serde(default)]
    pub matched_fields: Vec<String>,
}

// src/types.rs:350-366
pub struct FingerprintResult {
    pub status: ModuleStatus,
    pub candidates: Vec<FingerprintCandidate>,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub external_calls: u64,
}
```

`material_version_id` 的命名与实际值不一致：初始指纹写入 `m.id`（material 行 ID），不是 `version_no`；State 的 `knowledge_evidence.material_version_id` 同样存 material ID。[代码 `src/engine/actions.rs:787-791`；`src/store.rs:1088-1102`]

#### 3.4.4 预计算索引

```rust
// src/fingerprint/local_model.rs:26-37
pub(super) struct IndexEntry {
    pub kb_id: String,
    pub model: String,
    pub vector: Vec<f32>,
}

pub(super) struct CachedIndex {
    pub path: PathBuf,
    pub entries: Vec<IndexEntry>,
    pub dimension: usize,
}
```

`RawIndexEntry` 反序列化 `kb_id/model/vector`；索引行里的 `dim` 字段被忽略，维度从 vector 长度推导。[代码 `src/fingerprint/local_model.rs:40-45`、`47-108`]

#### 3.4.5 State 知识视图与输入

```rust
// src/types.rs:1021-1065（节选关键字段）
pub struct KnowledgeItemView {
    pub id: String,
    pub problem_id: String,
    pub kind: String,
    pub status: String,
    pub text: String,
    pub confidence: String,
    pub verify_by: Option<String>,
    pub evidence_refs: Vec<KnowledgeEvidenceRef>,
    pub created_round: Option<i64>,
    pub updated_round: Option<i64>,
    pub supersedes: Option<String>,
    pub superseded_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub revision: i64,
    pub nature: String,
    pub verification: String,
    pub lifecycle: String,
    pub project_revision: i64,
    pub material_scope: Value,
}

// src/types.rs:1175-1206
pub struct KnowledgeInput {
    pub text: String,
    pub evidence_refs: Vec<String>,
    pub confidence: Option<String>,
    pub verify_by: Option<String>,
}

pub struct SupersedeInput {
    pub old: String,
    pub new: KnowledgeInput,
}

pub struct StateUpdates {
    pub add_facts: Vec<KnowledgeInput>,
    pub add_assumptions: Vec<KnowledgeInput>,
    pub add_excluded: Vec<KnowledgeInput>,
    pub retract: Vec<String>,
    pub supersede: Vec<SupersedeInput>,
}
```

`KnowledgeInput` 没有 `kind/nature/project_revision/material_scope/kb_id/revision/source_revision` 字段；这些由服务端或上下文决定。[代码 `src/types.rs:1175-1206`]

### 3.5 关键字段语义

#### 3.5.1 `knowledge_items`

| 字段 | 类型 | 实际语义 | 默认/可空 | 生成者 | 可修改者/时机 | 权威性 | 可重建 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `id` | TEXT | 知识身份，`kn_<uuid>` | 非空 | Store `new_id("kn")` | 不修改 | 权威身份 | 否（重建会换 ID） |
| `problem_id` | TEXT | 所属工程 | 非空 | 创建路径 | 不修改 | 权威归属 | 否 |
| `kind` | TEXT | 兼容分类 `fact/assumption/excluded` | 非空 | 调用方 | 创建后不修改 | 兼容分类 | 否 |
| `text` | TEXT | 当前 revision 的正文投影 | 非空 | Store | 新 revision 时更新 | **投影，不是权威** | 可由 revision 重建 |
| `status` | TEXT | 兼容生命周期 `active/superseded/retracted` | `active` | Store | 新 revision 时更新 | 投影 | 可由 revision 重建 |
| `confidence` | TEXT | 模型/调用方自评 `high/medium/low` | `medium` | 调用方或上一版 | 新 revision 时可能更新 | 非核验、非可信度 | 否（原始输入） |
| `verify_by` | TEXT | 建议的核验方式/条件 | NULL | 调用方 | 新 revision 时 | 建议，不是核验记录 | 否 |
| `created_round/updated_round` | INTEGER | 创建/更新轮次 | NULL | Store | 新 revision | 审计辅助 | 否 |
| `supersedes` | TEXT | 兼容替代指针（旧 ID） | NULL | Store | 替代时 | 兼容指针 | 可由 revision 重建 |
| `created_at/updated_at` | TEXT | 时间 | 非空 | Store | 更新时 | 审计 | 否 |
| `head_revision` | INTEGER | 当前 revision 指针 | 1 | Store | 新 revision | 权威指针 | 可由 revision 重建 |

#### 3.5.2 `knowledge_revisions`

| 字段 | 类型 | 实际语义 | 默认/可空 | 生成者 | 可修改者/时机 | 权威性 | 可重建 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `(problem_id, knowledge_id, revision)` | 复合 | 知识版本主键 | 非空 | Store | 不修改 | 权威 | 否 |
| `kind` | TEXT | 创建时的兼容分类 | 非空 | Store | 不修改 | 权威分类 | 否 |
| `nature` | TEXT | 由 `kind` 映射：fact→claim、assumption→assumption、excluded→exclusion | `claim` | Store `knowledge_nature_for_kind` | 不修改 | 派生语义 | 可由 kind 重算，但 observation/conclusion 无写入路径 |
| `verification` | TEXT | 人工核验状态 | `unverified` | Store | 仅 `verify_knowledge_tx` | 权威人工裁定 | 否 |
| `lifecycle` | TEXT | 生命周期 | `active` | Store | retract/supersede | 权威 | 否 |
| `text` | TEXT | 该版本正文 | 非空 | 调用方 | 不修改 | **权威正文** | 否 |
| `confidence` | TEXT | 该版本自评 | `medium` | 调用方/上一版 | 新版本时 | 非权威可信度 | 否 |
| `verify_by` | TEXT | 建议核验条件 | NULL | 调用方/上一版 | 新版本时 | 建议 | 否 |
| `project_revision` | INTEGER | 记录时的工程版本 | 1 | Store | 不修改 | 适用范围快照 | 否 |
| `material_scope_json` | TEXT | 材料范围快照 | `{"kind":"unknown"}` | Store | **插入后由 `update_revision_scope_and_projection_conn` 更新** | 派生适用范围 | 可由证据重算，但当前会包含 contradicts 证据的材料 |
| `previous_revision` | INTEGER | 同 ID 上一版 | NULL | Store | 不修改 | 版本链 | 否 |
| `supersedes_*` | TEXT/INTEGER | 替代关系 | NULL | Store | 不修改 | 版本链 | 否 |
| `superseded_by_*` | TEXT/INTEGER | 被替代关系 | NULL | Store | 不修改 | 版本链 | 否 |
| `reason` | TEXT | 变更原因 | NULL | 调用方/Store | 不修改 | 审计 | 否 |
| `actor_type/actor_id` | TEXT | 操作者类型/ID | model/workflow | 调用方 | 不修改 | 审计 | 否 |
| `round/run_id` | INTEGER/TEXT | 轮次/决策运行 | NULL | 调用方 | 不修改 | 审计 | 否 |
| `created_at` | TEXT | 创建时间 | 非空 | Store | 不修改 | 审计 | 否 |

#### 3.5.3 `knowledge_evidence`

| 字段 | 类型 | 实际语义 | 默认/可空 | 生成者 | 可修改者/时机 | 权威性 | 可重建 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `knowledge_revision` | INTEGER | 绑定到具体知识版本 | 非空 | Store | 不修改 | 权威绑定 | 否 |
| `evidence_kind` | TEXT | `report/task/fingerprint/material/message/candidate/conclusion/source/probe/run/snapshot/ref` | 非空 | 解析器 | 不修改 | 引用类型 | 否 |
| `evidence_id` | TEXT | 目标 ID；无外键 | 非空 | 解析器 | 不修改 | 引用值 | 否 |
| `source_revision` | TEXT | 目标对象的“版本”字符串；不同 kind 语义不同 | `unknown` | 解析器 | 不修改 | **异质快照** | 否 |
| `relation` | TEXT | `supports/contradicts/context/provenance` | `provenance` | 解析器/核验 | 不修改 | 证据角色 | `context` 无生产者 |
| `material_version_id` | TEXT | material 证据时存 `materials.id` | NULL | 解析器 | 不修改 | 引用值 | 否 |
| `created_at` | TEXT | 引用创建时间 | 非空 | Store | 不修改 | 审计 | 否 |

#### 3.5.4 `project_revisions` / `state_changes` / `fingerprints` / `report_digests`

| 字段 | 实际语义 | 默认/可空 | 生成者 | 可修改者/时机 | 权威性 | 可重建 |
| --- | --- | --- | --- | --- | --- | --- |
| `project_revisions.revision` | 工程定义版本，等于 `problems.target_revision` | 非空 | Store/迁移 | 目标更新新增 | 权威 | 否 |
| `project_revisions.objective` | 目标文本 | 非空 | 创建/目标更新 | 目标更新新增 | 权威 | 否 |
| `project_revisions.scope_json` | 范围 | `{}`/unknown | 上一版/迁移 | 仅复制旧值，无 API 写入 | 权威但通常缺失 | 否 |
| `project_revisions.constraints_json` | 约束 | `[]` | 上一版/迁移 | 仅复制旧值 | 权威但通常缺失 | 否 |
| `project_revisions.acceptance_criteria_json` | 验收标准 | `[]` | 上一版/迁移 | 仅复制旧值 | 权威但通常缺失 | 否 |
| `project_revisions.stop_conditions_json` | 停止条件 | `[]` | 上一版/迁移 | 仅复制旧值 | 权威但通常缺失 | 否 |
| `state_changes.change_seq` | 题目内变更序号 | 非空 | Store | 不修改 | 权威顺序 | 否 |
| `state_changes.change_type` | 变更类型 | 非空 | 调用方 | 不修改 | 审计 | 否 |
| `state_changes.event_seq` | 关联通知事件序号 | NULL | 未使用 | 不修改 | 未实现 | 否 |
| `state_changes.evidence_refs_json` | 原始引用字符串 | `[]` | 调用方 | 不修改 | 审计，非结构化 | 否 |
| `fingerprints.candidates_json` | 候选快照 | `[]` | FingerprintService | 不修改 | 派生快照 | 可由 KB 重算，但历史内容不可复原 |
| `fingerprints.query_json` | 查询快照 | 始终 NULL | 未使用 | 不修改 | 未实现 | 否 |
| `report_digests.digest_json` | 报告摘要 | 非空 | finalize/backfill | 不修改 | 派生缓存 | 可由报告重算 |

### 3.6 知识实体、原始资料、摘要、向量与索引的关系

| 层 | 载体/键 | 关系 | 是否权威 | 可重建 |
| --- | --- | --- | --- | --- |
| 原始资料 | 上游 GitHub 仓库 + `source_commit` + `source_path` | KB 条目的来源；原始全文只在构建缓存/上游仓库 | 外部权威 | 需重新抓取 |
| 知识条目 | `ctf_kb.jsonl` 的 `id`（路径派生） | 一个 `source_path` 对应一个条目；512 个唯一路径 | 外部 KB 权威 | 可重跑构建 |
| 摘要/关键词/指纹短语 | 条目字段 `summary/keywords/fingerprints/highlights` | 由脚本抽取或 Qwen4 生成；`generated_by` 只标条目级 | 非权威，可能含模型幻觉 | 可重跑，但结果可能变化 |
| 向量 | `embeddings.jsonl` 的 `kb_id` + `model` | 一条目一向量；文档文本由 `build_kb_text` 决定 | 派生 | 可用同一模型重建 |
| 索引元数据 | `embeddings.meta.json` | 记录 KB sha256、逐条文档哈希、模型、维度、索引 sha256 | 派生审计 | 可重建 |
| 检索结果 | `fingerprints.candidates_json` | `kb_id` + 标题/来源/摘录/分数快照 | 派生快照 | 不能还原当时 KB 全文 |
| State 知识 | `knowledge_items/knowledge_revisions` | 与 KB 无 ID/revision 关联；只能由模型文本提议 | 工程内权威 | 版本历史可读，当前投影可重建 |

**结论**：摘要和向量都是派生数据；原始资料、摘要、向量、检索结果、State 知识之间没有一条可双向解析的版本链。当前只有 `source_commit`（粗粒度）和 `fingerprints` 快照（局部内容）能提供有限追溯。[代码][数据]

---

## 4. 现有知识内容与来源

### 4.1 “512 条”核实

`[数据]` 对 `data/knowledge/ctf_kb.jsonl` 逐行解析：

| 检查 | 结果 |
| --- | --- |
| 非空 JSONL 行数 | 512 |
| 唯一 `id` 数 | 512 |
| `ctfwiki:` 前缀 | 318 |
| `ctfskill:` 前缀 | 194 |
| 与 `data/knowledge/README.md:9`、`kb_stats.json:6` 的 `total_entries` | 一致（512） |
| 与 `sources_lock.json` 的 `ingested_entries` | 318 + 194 = 512 |

**结论：512 条仍然准确。** 但如上文所述，默认 `FingerprintConfig` 仍指向 16 条旧库；只有把 `kb_path` 指向 `data/knowledge/ctf_kb.jsonl`（示例配置的做法）时，运行时才会使用这 512 条。[代码 `baton.example.toml:136-140`；`src/config.rs:182`]

### 4.2 当前知识统计

#### 4.2.1 来源仓库与生成方式

| 来源仓库 | 条目数 | Qwen4 增强 | 脚本抽取 | 许可证 |
| --- | ---: | ---: | ---: | --- |
| `CTF-Wiki/CTF-Wiki` | 318 | 126 | 192 | `CC-BY-NC-SA-4.0` |
| `ljagiello/ctf-skills` | 194 | 90 | 104 | `MIT` |
| **合计** | **512** | **216（42.2%）** | **296（57.8%）** | — |

证据：`data/knowledge/kb_stats.json:75-96`；`data/knowledge/README.md:66-73`。`[数据]`

#### 4.2.2 类别

| 类别 | 条目数 | Qwen4 增强 | 脚本抽取 |
| --- | ---: | ---: | ---: |
| `pwn` | 191 | 48 | 143 |
| `reverse` | 78 | 38 | 40 |
| `crypto` | 82 | 32 | 50 |
| `misc` | 46 | 27 | 19 |
| `forensics` | 36 | 21 | 15 |
| `web` | 30 | 20 | 10 |
| `blockchain` | 21 | 10 | 11 |
| `android` | 14 | 7 | 7 |
| `ai-ml` | 9 | 9 | 0 |
| `osint` | 5 | 4 | 1 |

证据：`data/knowledge/kb_stats.json:7-74`；`data/knowledge/README.md:46-58`。`[数据]`

#### 4.2.3 语言与其他统计

| 指标 | 值 | 证据 |
| --- | --- | --- |
| 语言 | `zh=316`、`en=196` | `kb_stats.json`；`README.md:61-64` |
| 关键词总数 | 11,452 个（条目内计数）；平均 22.37/条；去重后 7,300 | `[数据]`；`README.md:71` |
| 带 `commands` 的条目 | 307 | `README.md:71` |
| `sources` 平均条数 | 4.59 | `README.md:72` |
| 带 `fingerprints` 的条目 | 512 | `kb_stats.json:103` |
| 生成方式 | `local-qwen4=216`、`script=296` | `kb_stats.json:93-96` |
| 人工编写 | 0（没有人工作者/审核字段） | `[数据]`；字段清单 |

### 4.3 内容长度、重复与缺失

#### 4.3.1 长度分布（Unicode 字符数）

`[数据]` 对 512 条字段直接统计：

| 字段 | 最小 | 中位数 | P90 | P99 | 最大 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `summary` | 12 | 111.5 | 184 | 280 | 280 |
| `excerpt` | 8 | 166.5 | 351 | 420 | 420 |
| `title` | 2 | 28 | 53 | 79 | 83 |

注：长度是 Unicode 码点计数，不是 token；`summary` 最大 280、`excerpt` 最大 420，与构建脚本的截断上限一致（`scripts/knowledge/build_kb.py:206-230`）。`[代码][数据]`

#### 4.3.2 重复条目

| 检查 | 结果 | 说明 |
| --- | --- | --- |
| 重复 `id` | 0 | 512 个唯一 ID；构建脚本会拒绝重复 ID |
| 重复 `source` | 0 | 512 个唯一主 URL |
| 重复 `source_path` | 0 | 512 个唯一路径；没有“同一文件生成多条” |
| 重复 `title` | 2 个值、4 行 | `题目`（`ctfwiki:crypto/streamcipher/lcg/challenge`、`ctfwiki:pwn/linux/user-mode/race-condition/problem`）；`Search`（`ctfskill:ctf-similar-search/search.py`、`search.sh`） |
| 重复 `summary` | 0 | — |
| 重复 `excerpt` | 2 个值、4 行 | QEMU monitor 两篇不同路径；web server-side-exec 两篇不同路径 |

**结论**：构建端只做 ID 唯一性与关键词去重，没有正文/摘要内容去重；存在少量跨路径重复内容。`[代码 `scripts/knowledge/build_kb.py:571-700`、`kb_common.py:1663-1672`；`[数据]`]

#### 4.3.3 缺少来源、版本、许可证

| 字段 | 缺失数（空/无） | 说明 |
| --- | ---: | --- |
| `source` | 0 | 每条都有主 URL；构建校验要求 `https://` |
| `source_repo` | 0 | 318 CTF-Wiki / 194 ctf-skills |
| `source_path` | 0 | 每条都有路径 |
| `source_commit` | 0 | 每个仓库固定一个 commit |
| `license` | 0 | `CC-BY-NC-SA-4.0` 或 `MIT` |
| `updated_at` | 0 | 全部为构建时间 `2026-12-20T05:31:37Z` |
| `generated_by` | 0 | `local-qwen4` 或 `script` |
| **条目级 revision** | **512 缺失** | 没有 revision 字段 |
| **内容 hash** | **512 缺失** | 条目本身没有 content hash；索引 meta 有逐条文档 hash，但不在 KB 条目中 |
| **作者/组织** | **512 缺失** | 只有来源仓库/URL，没有人字段 |
| **发布时间** | **512 缺失** | 只有 `updated_at`（构建时间）和 `source_commit` |
| **审核记录/审核人/审核时间** | **512 缺失** | 没有审核字段 |
| **可信度/核验状态/适用范围/已知限制** | **512 缺失** | 只有文档免责声明，没有条目字段 |

**结论：来源 URL、仓库、commit、许可证齐全；版本只是仓库级 commit；没有条目级版本、内容哈希、作者、审核、可信度、适用范围。** `[代码][数据]`

### 4.4 生成方式、原始资料与同源多条目

| 问题 | 结论 | 证据 |
| --- | --- | --- |
| 人工编写、脚本提取、模型生成占比 | 人工 0；脚本抽取 296（57.8%）；Qwen4 增强 216（42.2%）。这只是条目级 `generated_by`，不能说明具体字段由谁生成 | `[数据]`；`build_kb.py:97-204` |
| 是否保存原始资料 | 仓库内**不保存全文**，只保存 `excerpt`、`summary`、`source`/`sources`、`source_path`、`source_commit`。完整文档只在构建时的 `~/.cache/baton/knowledge-sources/`，本机当前不存在 | `data/knowledge/README.md:80-82`、`229`；`[数据]` |
| 是否存在同一来源生成多条知识 | 按 `(source_repo, source_path)` 统计，512 个路径各 1 条，**没有**同一文件多条；但存在 2 组跨路径重复摘录 | `[数据]` |
| 模型生成字段是否可区分 | 不可。`generated_by` 只标条目；`summary/keywords/category/fingerprints/highlights` 可能来自模型，也可能来自脚本回退或合并 | `build_kb.py:97-204`、`206-230` |
| 是否有原始资料版本 | 只有 `source_commit`（仓库级）；没有单文件 blob hash、抓取时间、内容 hash | `sources_lock.json:16-35`、`52-70`；`[数据]` |
| 是否有条目生命周期 | 没有。只有构建时间 `updated_at` | `[数据]` |

### 4.5 脱敏后的实际数据结构样例

以下 4 条来自 `data/knowledge/ctf_kb.jsonl` 的实际公开数据；为控制篇幅，`keywords/excerpt/sources/fingerprints/highlights` 做了截断或只保留部分元素，其余字段为实际值。未包含凭据、Token、真实 Flag 或攻击链；选择的是工具兼容性、文件格式、环境配置类条目。

#### 样例 1：文件格式/取证工具

```json
{
  "id": "ctfwiki:misc/prefix",
  "title": "取证隐写前置技术：file/strings/binwalk 与 Python struct 操作",
  "summary": "介绍 CTF Misc 类取证隐写题的前置技能，包括 file 命令识别文件类型、strings 提取可打印字符寻找线索、binwalk 分析文件内嵌结构，以及 Python struct 模块对二进制数据的打包与解包操作。",
  "source": "https://ctf-wiki.org/misc/prefix/",
  "keywords": ["file command", "strings", "binwalk", "struct.pack", "文件头识别", "隐写取证"],
  "excerpt": "大部分的 CTF 比赛中，取证及隐写两者密不可分……任何要求检查一个静态数据文件从而获取隐藏信息的都可以被认为是隐写取证题。",
  "sources": [
    {"title": "CTF-Wiki 中文文档", "url": "https://ctf-wiki.org/misc/prefix/"},
    {"title": "GitHub 源文件", "url": "https://github.com/CTF-Wiki/CTF-Wiki/blob/197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027/docs/zh/docs/misc/prefix.md"}
  ],
  "category": "misc",
  "language": "zh",
  "source_repo": "CTF-Wiki/CTF-Wiki",
  "source_path": "docs/zh/docs/misc/prefix.md",
  "license": "CC-BY-NC-SA-4.0",
  "generated_by": "local-qwen4",
  "updated_at": "2026-12-20T05:31:37Z",
  "source_commit": "197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027"
}
```

#### 样例 2：工具安装/API 用法

```json
{
  "id": "ctfwiki:reverse/tools/constraint/z3",
  "title": "Z3 定理证明器在逆向约束求解中的应用",
  "summary": "介绍 Z3 SMT 求解器的 Python 接口安装与基本用法，涵盖整型、实数、位向量、布尔变量的创建与类型转换，用于逆向工程中的约束求解场景。",
  "source": "https://ctf-wiki.org/reverse/tools/constraint/z3/",
  "keywords": ["z3-solver", "Z3", "SMT solver", "约束求解", "pip install z3-solver"],
  "excerpt": "Z3 solver 是由微软开发的可满足性模理论求解器……在 CTF 逆向题中，我们可以使用 z3 来辅助求解。",
  "sources": [
    {"title": "CTF-Wiki 中文文档", "url": "https://ctf-wiki.org/reverse/tools/constraint/z3/"},
    {"title": "参考链接：Z3 solver", "url": "https://github.com/Z3Prover/z3"}
  ],
  "category": "reverse",
  "language": "zh",
  "source_repo": "CTF-Wiki/CTF-Wiki",
  "source_path": "docs/zh/docs/reverse/tools/constraint/z3.md",
  "license": "CC-BY-NC-SA-4.0",
  "generated_by": "local-qwen4",
  "updated_at": "2026-12-20T05:31:37Z",
  "source_commit": "197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027"
}
```

#### 样例 3：环境配置/源码编译（脚本抽取）

```json
{
  "id": "ctfwiki:pwn/virtualization/qemu/environment/build-qemu",
  "title": "QEMU 下载与编译",
  "summary": "本文介绍如何从源码编译 QEMU。 我们可以前往 qemu 的官网下载对应版本的源码：",
  "source": "https://ctf-wiki.org/pwn/virtualization/qemu/environment/build-qemu/",
  "keywords": ["QEMU", "virtualization", "build qemu", "源码", "编译"],
  "excerpt": "本文介绍如何从源码编译 QEMU；我们可以前往 qemu 的官网下载对应版本的源码：",
  "sources": [
    {"title": "CTF-Wiki 中文文档", "url": "https://ctf-wiki.org/pwn/virtualization/qemu/environment/build-qemu/"},
    {"title": "参考链接：qemu 的官网", "url": "https://download.qemu.org"}
  ],
  "category": "pwn",
  "language": "zh",
  "source_repo": "CTF-Wiki/CTF-Wiki",
  "source_path": "docs/zh/docs/pwn/virtualization/qemu/environment/build-qemu.md",
  "license": "CC-BY-NC-SA-4.0",
  "generated_by": "script",
  "updated_at": "2026-12-20T05:31:37Z",
  "source_commit": "197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027"
}
```

#### 样例 4：工具安装脚本（英文/MIT）

```json
{
  "id": "ctfskill:scripts/install_ctf_tools.sh",
  "title": "Install CTF tools",
  "summary": "Bootstrap common tooling for the solve-challenge skill. Usage: bash scripts/install_ctf_tools.sh [OPTIONS] MODE",
  "source": "https://github.com/ljagiello/ctf-skills/blob/main/scripts/install_ctf_tools.sh",
  "keywords": ["Install CTF tools", "bash", "Bootstrap", "tooling"],
  "excerpt": "Bootstrap common tooling for the solve-challenge skill. Usage: bash scripts/install_ctf_tools.sh [OPTIONS] MODE",
  "sources": [
    {"title": "ctf-skills 源文件", "url": "https://github.com/ljagiello/ctf-skills/blob/main/scripts/install_ctf_tools.sh"},
    {"title": "ctf-skills 锁定版本源文件", "url": "https://github.com/ljagiello/ctf-skills/blob/2454bf231ce42316a78aa31d6f677519ffc8aad1/scripts/install_ctf_tools.sh"}
  ],
  "category": "misc",
  "language": "en",
  "source_repo": "ljagiello/ctf-skills",
  "source_path": "scripts/install_ctf_tools.sh",
  "license": "MIT",
  "generated_by": "script",
  "updated_at": "2026-12-20T05:31:37Z",
  "source_commit": "2454bf231ce42316a78aa31d6f677519ffc8aad1"
}
```

**样例说明**：这些条目没有 `content_hash`、`revision`、`author`、`review`、`trust`、`scope` 字段；如果 V2 需要这些能力，只能新增字段或另建来源/版本表。`[推断]`

---

## 5. 现有小模型与知识库的关系（重点）

### 5.1 模型名称、参数规模与基础模型

| 项 | 值 | 证据 |
| --- | --- | --- |
| 模型 ID | `baton-ctf-qwen3-embedding-0.6b` | `models/fingerprint/qwen3-embedding-0.6b-ctf/training_config.json:4`；`scripts/fingerprint/common.py:37` |
| 基础模型 | `Qwen/Qwen3-Embedding-0.6B` | `training_config.json:7`；`merge_meta.json` |
| 总参数 | 600,822,784 | `training_config.json:52` |
| 可训练参数 | 5,046,272（LoRA r=8, alpha=16） | `training_config.json:51`；`adapter_config.json` |
| 维度 | 1024 | `embeddings.meta.json:12`；`common.py:39` |
| 架构 | Qwen3Model，28 层，hidden 1024，16 heads，8 KV heads，vocab 151669 | `models/fingerprint/qwen3-embedding-0.6b-ctf/config.json` |
| 池化 | `last_token` | `merge_meta.json`；`training_config.json` |
| 权重格式 | bfloat16 合并模型，约 1.2 GB；LoRA adapter 约 19 MB；基座约 1.1 GB | `ls -l`、`du -sh` |
| 许可证 | 基座 Apache-2.0；adapter 由本地 KB 训练 | `merge_meta.json`；`training_config.json` |

### 5.2 模型的实际职责与类型

- **类型：Embedding（检索向量），不是分类、生成或 Rerank。** `adapter_config.json` 的 `task_type = FEATURE_EXTRACTION`；`serve_embeddings.py` 只提供 `/v1/embeddings`。[代码/记录]
- **职责：把材料指纹/报告文本编码为查询向量，与预计算 KB 文档向量做余弦相似度，返回候选知识条目。** `local_model` 后端只编码查询，KB 向量来自 `embeddings.jsonl`；`embedding` 后端则每次把查询 + KB 文档一起发给远端 embeddings 端点。[代码 `src/fingerprint/local_model.rs:240-390`；`src/fingerprint/embedding.rs:394-520`]
- **不负责：** 摘要生成、分类、关键词生成、知识审核、事实核验、任务决策。KB 构建中的摘要/分类/关键词由另一个本地 Qwen4-35B 模型离线生成，不在运行时。[代码 `scripts/knowledge/qwen_enrich.py:41-64`；`sources_lock.json:8-10`]
- **不是“知识库管理员”。** 模型只返回候选，不写入 KB，也不写入 State 知识表；`FingerprintService` 只写 `fingerprints` 表。[代码 `src/store.rs:3896-3955`]

### 5.3 输入/输出数据结构与运行方式

| 层 | 输入 | 输出 | 证据 |
| --- | --- | --- | --- |
| `local_model` 查询 | `FingerprintInput`（filename/kind/probe/local_text/share_allowed）→ 查询文本 | `FingerprintResult { status, candidates, backend, error, usage, external_calls }` | `src/types.rs:337-366`；`src/fingerprint/local_model.rs:240-275` |
| KB 预计算 | `KbEntry` 的 title/summary/keywords/fingerprints/excerpt/category/commands → `build_kb_text` | 1024 维向量，写 `embeddings.jsonl` | `scripts/fingerprint/common.py:291-360`；`build_index.py:145-170` |
| 远程 `embedding` | `[query, kb_1, ..., kb_n]` | 每项一个向量；Rust 端余弦相似度 | `src/fingerprint/embedding.rs:490-520` |
| 本地服务 | OpenAI 兼容 `{"model","input"}` | `{"data":[{"embedding":[...],"index":i}],...}` | `scripts/fingerprint/serve_embeddings.py:241-330` |
| 融合 | 语义候选 + 关键词候选 | RRF 排序后的候选；`matched_fields` 标 `hybrid:both/local-keyword` | `src/fingerprint/fusion.rs:51-140` |

运行方式：

- `local`：进程内关键词匹配，无模型、无网络。[代码 `src/fingerprint/local.rs:365+`]
- `embedding`：调用配置的 OpenAI 兼容 embeddings 端点；每次请求重算 KB 向量，不使用预计算索引。[代码 `src/fingerprint/embedding.rs:394-520`]
- `local_model`：调用 loopback 本地端点编码查询，KB 向量来自 `embeddings.jsonl`；可自动拉起 `serve_embeddings.py`。[代码 `src/embedding_service.rs:30-41`、`228-255`]
- `fusion=true`：在 `embedding`/`local_model` 成功结果上追加关键词通道，RRF 融合；语义失败时不会降级为纯关键词。[代码 `src/fingerprint/mod.rs:500-585`；`fusion.rs:26-70`]

### 5.4 模型文件与配置管理

| 项 | 现状 | 证据 |
| --- | --- | --- |
| 权重位置 | `models/fingerprint/qwen3-embedding-0.6b-ctf`（合并）、`...-lora`（adapter）、`.../base`（基座） | `merge_meta.json`；`ls` |
| 是否提交仓库 | 否，`/models/fingerprint/` 被 `.gitignore` 忽略 | `.gitignore:12-14` |
| 训练配置 | `training_config.json` 随合并模型/adapter 保存 | `training_config.json` |
| 合并记录 | `merge_meta.json` 记录 base/adapter/output/model_id/pooling/license | `merge_meta.json` |
| 运行配置 | `fingerprint.model`、`fingerprint.index_path`、`embedding_service.model`、`[models.embedding]` | `baton.example.toml:130-160`；`src/config.rs:137-190` |
| 模型 ID 校验 | 索引每行 `model` 必须等于 `fingerprint.model`；否则 `local_model` 报错 | `src/fingerprint/local_model.rs:172-182`、`312-333` |
| 服务端模型校验 | `serve_embeddings.py` 接受任意非空请求 `model` 并回显；不校验是否与已加载模型一致 | `scripts/fingerprint/serve_embeddings.py:324-330` |
| 模型卡 | `qwen3-embedding-0.6b-ctf-lora/README.md` 是 PEFT 默认模板，核心字段仍为 `[More Information Needed]` | `models/fingerprint/qwen3-embedding-0.6b-ctf-lora/README.md` |

### 5.5 版本、知识数据版本与更新/更换

| 问题 | 结论 | 证据 |
| --- | --- | --- |
| 模型版本 | 运行名 `ctf-lora-v1`；模型 ID `baton-ctf-qwen3-embedding-0.6b`；没有语义化版本号 | `training_config.json:2-4` |
| 训练数据来源 | 由 `prepare_dataset.py` 从 KB 自动生成合成查询；train 6156 行，targets 358 | `training_config.json:13-18`；`fp_dataset_meta.json:529-532` |
| 训练数据是否在仓库 | 否，`fp_train/dev/test.jsonl` 被忽略；只有 meta 与训练配置/日志 | `.gitignore:19-23` |
| 评估记录 | 有 `eval_report.md`、`eval_metrics.json`；test 上微调模型 Top-1 55.6%，关键词基线 68.5% | `scripts/fingerprint/results/eval_report.md:19-32` |
| 模型版本与 KB 数据版本是否绑定 | **记录上部分绑定，运行时未强制。** 训练配置与索引 meta 记录 `kb_sha256`，但 Rust 不读该哈希；索引只校验 model/ID/维度 | `training_config.json:13`；`embeddings.meta.json:18`；`local_model.rs:172-182`、`312-333` |
| 数据集 meta 的 KB 哈希 | `fp_dataset_meta.json:6` 为 `04f8689d...`；当前 KB 与训练配置为 `a9a01b44...`。两者条目数都是 512，但记录的哈希不同 | `[数据]` |
| 更新 KB 是否需要重新训练 | **不强制。** `local` 立即可用；`embedding` 每次请求重算 KB；`local_model` 必须重建索引，模型可继续使用；模型质量是否足够是另一问题 | `[代码]`；`build_index.py` |
| 更换模型是否需要重新生成向量/索引 | `local_model` 是，索引 `model` 必须匹配；`embedding` 没有持久索引，但 KB 文档向量每次重算；`local` 不用模型 | `local_model.rs:172-182`；`embedding.rs:490-520` |
| 模型不可用时的兼容行为 | 无静默回退：`embedding/local_model` 返回 Error/Timeout；fusion 不执行；`local` 不受影响；自动拉起失败只记录 warn | `src/fingerprint/mod.rs:350-470`、`527-585`；`src/engine/mod.rs:481-517` |
| 是否存在多个相似职责模型 | 运行时不存第二个 embedding 模型；Qwen4-35B 仅离线做 KB 增强；Workflow/Probe/Dialogue 的 chat 模型是不同角色，不是相似检索模型 | `[代码]`；`sources_lock.json:8-10`、`baton.example.toml:130-160` |

**模型与 KB 更新关系（事实）**：

- `local_model` 的 KB 文档文本由 `scripts/fingerprint/common.py:build_kb_text` 生成，训练与索引共用同一函数；因此训练/索引的文档表示一致。[代码]
- 远程 `embedding` 的 KB 文档文本由 `src/fingerprint/embedding.rs:kb_embedding_text` 生成，只含 title/summary/keywords/excerpt，不含 `fingerprints/category/commands`；与训练/索引的 `build_kb_text` **不同**。[代码]
- `serve_embeddings.py` 默认给**每个输入**（包括 KB 文档）加查询 instruction；`local_model` 只发送查询，所以不受影响；若把该服务当作 `embedding` 后端的端点，KB 文档也会被加 instruction。[代码 `serve_embeddings.py:9-17`、`process_text`]
- 因此“同一个 0.6B 模型”在 `embedding` 与 `local_model` 两种模式下的文档表示并不完全一致，检索结果不应假定等价。[代码][推断]

### 5.6 训练数据、评估记录与可复现性

| 记录 | 内容 | 证据 |
| --- | --- | --- |
| 训练配置 | 3 epochs、80 steps、batch 4、lr 2e-4、temperature 0.05、hard negatives 1、CPU | `training_config.json:20-50` |
| 训练结果 | 80 steps 完成，last_loss 0.5906，last_train_accuracy 0.75，耗时 2109.8s | `training_config.json:55-62` |
| 训练日志 | `train_log_ctf-lora-v1.jsonl` | `scripts/fingerprint/results/` |
| 评测 | dev/test + external eval_queries；Top-1/Top-3/Top-5/MRR/阈值 | `eval_report.md:19-55` |
| 评测基线 | 微调 55.6%，基座 36.3%，关键词 68.5%，TF-IDF 54.1%（test Top-1） | `eval_report.md:23-26` |
| fusion 结果 | `baton.example.toml:145-147` 注释记录 fusion=true 时 test Top-1 77.5%/Top-3 92.7%/MRR 0.854；该结果没有出现在 `eval_report.md` | `baton.example.toml:145-147` `[记录]` |
| 可复现性 | 训练/索引代码在仓库；训练数据、权重、基座在 `.gitignore`；元数据含绝对路径 `/home/<user>/...` | `.gitignore`；`embeddings.meta.json:4-8`、`17` |

**结论**：训练代码与评测记录存在，模型不是“训练代码不在仓库”的情况；但完整复现需要仓库外的数据集/权重，且当前元数据路径不可移植。`[代码][记录]`

### 5.7 本节结论

1. 0.6B 模型是**检索用 embedding 模型**，不是知识生成/分类模型。
2. 它与 KB 的关系是“KB 文档 → 向量索引 → 查询相似度 → 候选”；候选只是参考，不自动成为 State 事实。
3. 模型版本、KB 版本、索引版本有元数据记录，但运行时只校验 model/ID/维度，不校验内容哈希；数据集/训练/索引之间存在可观察的哈希不一致。
4. 更新 KB 不强制重新训练模型；`local_model` 必须重建索引，`embedding` 每次重算，`local` 无需模型。
5. 没有多个相似职责的 embedding 模型；Qwen4-35B 是离线增强模型，不应与 0.6B 检索模型混为一谈。

---

## 6. 知识的生命周期（重点）

### 6.1 外部 KB 的生命周期

| 阶段 | 是否存在 | 当前实现 | 证据 |
| --- | --- | --- | --- |
| 创建 | 存在（离线） | 从上游 Markdown/脚本抽取候选 | `scripts/knowledge/extract_candidates.py` |
| 导入 | 存在（离线） | `fetch_sources.py` 浅克隆 + sparse checkout；不读 Baton 工程 | `docs/KNOWLEDGE_BASE.md:26-28`；`data/knowledge/README.md:229` |
| 解析 | 存在 | Markdown 标题/首段/代码块/链接/frontmatter 解析 | `scripts/knowledge/kb_common.py:524-883` |
| 摘要 | 存在（部分条目） | 216 条经 Qwen4 增强；其余脚本摘要；长文 map-reduce | `data/knowledge/README.md:11`、`231` |
| 分类 | 存在 | 路径类别 + 模型分类归一化；10 类 | `kb_common.py:1020-1141` |
| 去重 | 部分 | 唯一 ID、关键词去重；没有正文/摘要内容去重 | `build_kb.py:571-700`；`[数据]` |
| 审核 | **不存在** | 没有人工审核记录/审核人/审核时间；只有脱敏和字段校验 | `build_kb.py:206-230`、`571-700` |
| 发布 | 存在（离线） | `build_kb.py` 原子写 `ctf_kb.jsonl` + stats + lock + README | `kb_common.py:117-143`；`build_kb.py:571-700` |
| 修改 | 存在（重跑覆盖） | 重跑构建，`updated_at` 变化；ID 不变（路径不变）；无 revision | `[代码]` |
| 替代 | **不存在** | 没有 `supersedes`/`superseded_by` 字段 | `[数据]` 字段清单 |
| 撤回 | **不存在** | 没有 `retracted` 状态/tombstone | `[数据]` |
| 归档 | **不存在** | 没有 archived 状态/归档目录 | `[数据]` |
| 删除 | 仅物理删除 | 源条目消失或文件重建后条目消失；没有 tombstone，旧引用仍指向 `kb_id` | `[代码][推断]` |

### 6.2 State Knowledge 的生命周期

| 阶段 | 是否存在 | 当前实现 | 证据 |
| --- | --- | --- | --- |
| 创建 | 存在 | 模型 `state_updates.add_*` 或 legacy 列表；或迁移回填 | `src/store.rs:1627-1726`、`1738-1884`、`2319-2351`；`src/engine/rounds.rs:2065-2138` |
| 导入 | 无外部 KB 导入 | 只能由模型看到上下文后重新表述为 `KnowledgeInput` | `[代码]` |
| 解析 | 不存在 | 模型直接给出文本，没有外部文档解析 | `[代码]` |
| 摘要 | 不存在 | 知识正文就是模型/人工给的文本 | `[代码]` |
| 分类 | 部分 | `kind` 由调用方选择 `fact/assumption/excluded`；`nature` 由 `kind` 映射 | `src/store.rs:739-745` |
| 去重 | 部分 | 精确同文本 + 同 `project_revision` + 同 `material_scope` 复用身份；不做模糊/语义去重 | `src/store.rs:1589-1625`、`1738-1884` |
| 审核 | 部分 | 人工 `verify/dispute/refute` 追加 revision；模型不能覆盖人工结果 | `src/store.rs:1979-2116` |
| 发布 | 存在 | 当前 `head_revision` 生效；`lifecycle=active`；投影到 `state_json` | `src/store.rs:2437-2475`；`src/engine/rounds.rs:2144-2167` |
| 修改 | 部分 | 通过替代/核验/撤回追加新 revision；没有原地改正文 API | `src/store.rs:1817-1870`、`2052-2093`、`2212-2250` |
| 替代 | 存在 | `supersede_knowledge_tx`：旧条目标 `superseded`，新条目 `supersedes` 旧 | `src/store.rs:2119-2317` |
| 撤回 | 存在 | `retract_knowledge_tx`：新 revision `lifecycle=retracted` | `src/store.rs:1887-1977` |
| 归档 | **不存在** | 没有 archived 生命周期 | `src/store.rs:224-226` |
| 删除 | 仅级联删除 | 没有知识删除 API；删除 problem 才级联；无 tombstone | `src/store.rs:200-258` |

### 6.3 逐项回答

1. **当前知识是否拥有稳定的唯一 ID？**
   - 外部 KB：有，`ctf_kb.jsonl` 的 `id` 由 `source_repo + source_path` 派生（`make_entry_id`），路径不变则 ID 稳定；但它不是内容哈希，重命名/移动路径会换 ID。[代码 `scripts/knowledge/kb_common.py:1663-1672`]
   - State：有，`knowledge_items.id` 为 `kn_<uuid>`；同一身份跨 revision 稳定。[代码 `src/store.rs:1627-1673`]
   - 两者不是同一套 ID，也没有映射表。[代码]

2. **修改正文之后 ID 是否变化？**
   - 外部 KB：**不变**（同一路径重建），因为 ID 不含内容哈希；正文可以在同 ID 下变化。[代码][推断]
   - State：**没有原地改正文路径**。`supersede` 会创建新 `knowledge_id` 并让旧 ID 进入 `superseded`；`verify/dispute/refute` 不改正文。因此“改正文”在 State 表现为新 ID + 旧 ID 版本链。[代码 `src/store.rs:2119-2317`]

3. **是否存在独立 revision？**
   - 外部 KB：**没有**。只有 `source_commit`（仓库级）和 `updated_at`（构建时间）。[代码/数据]
   - State：**有**。`knowledge_revisions` + `knowledge_items.head_revision`。[代码]

4. **是否保存历史正文？**
   - 外部 KB：**没有**。文件只保留当前版本；旧版本只在 git 历史或上游仓库中。[代码/推断]
   - State：**有**。每次 add evidence/retract/supersede/verify 都插入新 revision，旧 revision 保留。[代码 `src/store.rs:1817-1870`、`1916-1937`、`2240-2261`、`2052-2093`]

5. **是否能够恢复旧版本？**
   - 外部 KB：没有 API；只能从 git/上游重新构建。
   - State：Store 有 `list_knowledge_revisions`，但没有“把旧 revision 设为 head”的 API/函数；HTTP 也没有历史路由。[代码 `src/store.rs:4245-4297`；`src/http.rs:137-181`]

6. **是否记录修改人和修改原因？**
   - 外部 KB：**没有**。没有 actor/reviewer/reason 字段。[数据]
   - State：**有**。`knowledge_revisions.actor_type/actor_id/reason/round/run_id`；`state_changes.actor_*`/`reason*`。[代码]

7. **是否能够撤回错误知识？**
   - 外部 KB：**没有**状态；只能删除/重写文件。
   - State：**有**。模型可通过 `state_updates.retract` 撤回未核验知识；人工可通过 `dispute/refute` 标记，但没有独立“人工 retract”动作；人工已核验/争议/证伪的知识模型不能撤回/替代。[代码 `src/store.rs:1887-1977`、`1910-1915`、`2140-2148`]

8. **是否能够标记过期知识？**
   - 外部 KB：**没有**。只有 `updated_at`。
   - State：**没有显式 `expired`**。`verify_by` 是自由文本；`lifecycle` 只有 active/superseded/retracted；`verification` 有 disputed/refuted。过期只能表达为 disputed/refuted/retracted 或人工文本。[代码 `src/store.rs:224-226`、`src/types.rs:1021-1065`]

9. **是否区分未核验、已核验、有争议和已证伪？**
   - 外部 KB：**不区分**。没有核验字段。
   - State：**区分**。`verification IN ('unverified','verified','disputed','refuted')`；默认 `unverified`。[代码 `src/store.rs:222-226`]
   - 补充：`disputed/refuted` 不会改变 `lifecycle`（仍为 `active`）；`bounded_knowledge_items` 只按 `status=active` 过滤，因此争议/证伪条目仍会进入决策上下文的 `knowledge` 区（带 `verification` 标记），但会从 `state_json.facts` 投影中排除。[代码 `src/store.rs:2437-2475`；`src/engine/rounds.rs:1458-1470`]

10. **删除或更新知识后，旧工程的引用如何处理？**
    - 外部 KB：没有“旧工程引用”表；`fingerprints.candidates_json` 保存的是当时的 `kb_id/title/source/excerpt/score` 快照。KB 更新/删除后，旧快照仍可展示，但无法解析到当时 revision；若 `local_model` 索引未重建，可能报“索引引用不存在的知识库条目”。[代码 `src/store.rs:3896-3955`；`src/fingerprint/local_model.rs:312-333`]
    - State：旧 revision 保留；`knowledge_evidence` 绑定旧 revision；`knowledge_items` 当前投影指向新 head。旧工程（同题目）可以通过 Store 方法读旧 revision，但没有 HTTP/UI。跨题目没有知识引用。[代码]

11. **原始资料变化后，派生数据如何保持一致？**
    - 外部 KB：没有自动一致性机制。KB 构建记录 `source_commit`；源仓库新 commit 不会自动触发重建。索引 meta 记录 KB sha256，但运行时只校验 model/ID/维度；KB 变化而索引未重建时可能返回旧向量。[代码/推断]
    - State：没有“原始资料变化 → 知识自动重验”的机制。`knowledge_evidence.source_revision` 是引用时的快照，材料新增版本不会自动使旧知识失效；`project_revision` 只区分工程定义版本，不区分材料版本；`material_scope` 记录引用时的材料 ID/版本/sha，但不会监听材料变化。[代码 `src/store.rs:1088-1102`、`1266-1310`、`1532-1542`]

### 6.4 生命周期结论

- **外部 KB：有“构建/发布/覆盖”，没有“版本/审核/撤回/归档/删除治理”。**
- **State Knowledge：有“身份/版本/核验/撤回/替代/历史读方法”，但没有“历史恢复 API/重新激活/归档/物理删除治理”。**
- **两者没有共享生命周期。** 外部 KB 的变更不会自动更新 State；State 的知识也不会回流外部 KB。[代码][推断]

---

## 7. 知识来源与可信程度

### 7.1 当前是否记录这些字段

| 字段 | 外部 KB | State Knowledge | 说明 |
| --- | --- | --- | --- |
| 原始来源 URL | 有：`source` + `sources[]` | 有：`knowledge_evidence.evidence_id`（引用 report/material/...） | KB 的 `sources[]` 运行时被忽略，只有 `source` 进入候选 |
| 作者或组织 | **无** | 无（只有 actor_type/actor_id，表示操作者，不是原作者） | — |
| 仓库及 commit | 有：`source_repo`、`source_path`、`source_commit` | 无 | 运行时忽略 |
| 发布时间 | **无** | 无 | `updated_at` 是构建时间，不是上游发布时间 |
| 采集时间 | 部分：`updated_at` 构建时间；`sources_lock.commit_date` 是上游 commit 日期 | `created_at` 是知识记录时间 | 没有逐条抓取时间 |
| 许可证 | 有：`license`（条目级） | 无 | 运行时忽略 |
| 内容 Hash | **条目级无**；索引 meta 有逐条文档哈希 | 无（证据引用有 source_revision） | KB 条目本身无 content hash |
| 原始资料版本 | 只有 `source_commit`（仓库级） | `source_revision`（材料/报告/消息等快照） | 没有单文件 blob revision |
| 摘要生成方式 | 有：`generated_by`（条目级） | `actor_type/actor_id`（知识创建者） | 无法区分具体字段由模型还是脚本生成 |
| 人工审核记录 | **无** | 有：`verification`、`reason`、`actor`、revision | 外部 KB 没有审核 |
| 最后核验时间 | **无** | 没有独立字段；核验 revision 的 `created_at` 可作近似 | — |
| 来源可信程度 | **无** | **无** | 没有 trust/authority 字段 |
| 内容核验状态 | **无** | 有：verified/disputed/refuted/unverified | 只适用于 State 知识 |
| 适用范围 | **无**（只有 category/tags） | 有：`project_revision`、`material_scope` | `material_scope` 可能为 unknown，且会包含 contradicts 证据材料 |
| 已知限制条件 | 只有 README/免责声明 | 只有 `verify_by` 自由文本 | 没有结构化限制字段 |

### 7.2 是否混用了不同语义

| 概念 | 现有字段 | 代码中的实际语义 | 不能据此推出 |
| --- | --- | --- | --- |
| 来源可信度 | `source`、`source_repo`、`source_commit`、`license` | 来源地址/版本/许可证 | 内容正确、权威、已审核 |
| 内容正确性 | `verification`（State） | 人工裁定 | 来源可信、模型置信 |
| 检索相关性 | `FingerprintCandidate.score` | 关键词分数或余弦相似度（或 RRF 归一化分数） | 内容正确、适用当前工程 |
| 当前工程适用性 | `project_revision`、`material_scope`（State） | 记录时的工程版本/材料集合 | 当前材料版本仍适用、证据支持正文 |
| 模型自身置信度 | `confidence`（State） | 模型/调用方给的 high/medium/low | 人工核验、校准概率、来源可信 |
| 证据角色 | `knowledge_evidence.relation` | supports/contradicts/context/provenance | 证据强度/独立性/正确性 |
| 来源独立性 | `SourceReference.independent_evidence_count` / `shared` | 去重 URL 后的“kind 数量” | 真正独立来源数（同一来源可产生多 kind） |

**重点检查结论**：

- `score` 不是可信度，只是检索相关性；`confidence` 不是核验，只是模型/调用方自评；`verification` 是人工裁定；`material_scope` 是适用范围快照；`source_revision` 是引用时的目标版本字符串。代码没有统一的可信度模型，也没有“来源可信度 vs 内容正确性”的双轴字段。[代码]
- `nature` 由 `kind` 机械映射，不能表达 `observation`/`conclusion`；`kind=fact` 不等于“已核验事实”。[代码 `src/store.rs:739-745`]
- `source_revision` 的语义随 `evidence_kind` 变化：material 是 `vN:sha256`，report 是 `attempt_id`，fingerprint/message/conclusion/run/snapshot 是 `created_at`，candidate 是 `status`，未知 kind 是 `unresolved`。[代码 `src/store.rs:1088-1180`]

### 7.3 结论

外部 KB 只记录了“来源地址、仓库、commit、许可证、生成方式”，没有可信度、审核、适用范围、限制条件；State Knowledge 有核验和适用范围，但没有来源可信度、作者、内容哈希。两者不能互相替代，也不能仅凭字段名认为“可信度”已经实现。[代码]

---

## 8. 知识引用与可追溯性（重点）

### 8.1 能否区分“检索到/展示/被判断引用”

| 层级 | 是否可判定 | 当前存储 | 限制 |
| --- | --- | --- | --- |
| 一条知识曾被检索到 | **部分可以** | `fingerprints` 行 + `candidates_json`（`kb_id/title/source/excerpt/score`） | 只在指纹任务运行时写入；不是所有检索都落库；没有 `kb_revision` |
| 一条知识实际被展示 | **不可以** | 无字段 | `DecisionContext` 会按最新指纹、`kb_id` 去重、最多 30 条、字符预算截断；这些展示决策不落库 |
| 一条知识被某次工程判断明确引用 | **部分可以** | `knowledge_evidence` 可引用 `fingerprint:<id>`/`source:<...>`；`state_changes.evidence_refs_json` 保存原始引用 | 没有 `kb_id` 字段；模型不能结构化引用 KB 条目；`source` 解析为 `unresolved` provenance；`conclusions.evidence_json` 不保存 KB 引用 |

结论：系统能保存“检索结果快照”，但不能可靠区分“展示过”和“被判断引用过”。外部 KB 条目没有进入 State 的正式引用契约。[代码]

### 8.2 是否保存知识 ID / revision

| 项 | 外部 KB | State |
| --- | --- | --- |
| 知识 ID | 有：`kb_id` 在 `candidates_json` 中 | 有：`knowledge_id` |
| revision | **无** | 有：`knowledge_revision` / `head_revision` |
| 引用时间 | 有：`fingerprints.created_at`；`knowledge_evidence.created_at` | 有 |
| 引用来源 | 有：`kind=initial/report`、`task_id/attempt_id/material_id`、`backend` | 有：`evidence_kind/id`、`actor`、`run_id` |
| 原始内容定位 | 只有 `excerpt` 快照 + `source` URL；没有全文/revision/hash | 有旧 revision 正文；但证据目标可能已变 |
| 截断标记 | **无** | **无**（`evidence_refs` 最多 16 项、上下文最多 60 条/12k 字符，但没有 truncated 标记） |
| 失效判断 | **无**；索引只校验 ID 存在 | **无**；旧 revision 仍可读，但没有“证据已失效”标记 |
| 引用者/工程 | 有：`problem_id`、`task_id`、`attempt_id` | 有：`problem_id`、`actor_*`、`run_id` |
| 修改后旧引用是否可解析 | 快照可展示；当前 KB 可能已变/删除；无 revision | 旧 revision 可解析；当前投影/证据目标可能已变 |
| 检索历史是否被 retention 裁剪 | `fingerprints` 不裁剪（无 retention）；`events` 可裁剪 | `state_changes` 不裁剪；`events` 可裁剪 |
| 是否重复计算同一证据 | 可能：同一来源可由 fingerprint/search/dialogue 多种 kind 进入 `sources`；`independent_evidence_count` 按 kind 计数 | 可能：同一 report 的指纹快照与 report 本身可分别作为 evidence；没有按底层来源去重 |

### 8.3 引用记录的实际限制

1. `fingerprints` 行只保存候选快照，不保存当时 KB 的 revision、内容哈希或完整正文。[代码 `src/store.rs:78-92`、`3896-3955`]
2. `knowledge_evidence` 没有 `evidence_id` 外键；目标被直接删除/替换时，引用不会自动失效。[代码 `src/store.rs:247-258`]
3. `source_revision` 不是统一版本号；它只是不同 kind 的“当时字符串”。[代码 `src/store.rs:1088-1180`]
4. `state_changes.evidence_refs_json` 保存原始字符串，未结构化；`state_change_input_for_knowledge` 只 `take(16)`。[代码 `src/store.rs:1410-1437`]
5. `conclusions.evidence_json` 保存报告/任务/候选等，不保存 KB 条目；`decision_runs.plan_json` 保存模型计划，但计划 schema 没有 `knowledge_refs` 字段。[代码 `src/types.rs:1208-1225`；`src/engine/rounds.rs:1784-1800`]
6. 检索历史没有独立事件表；`events` 可被 `event_retention` 裁剪，但 `fingerprints`/`state_changes` 不裁剪。[代码 `src/store.rs:3386-3430`]

### 8.4 脱敏后的引用记录样例

以下为**结构示例**：`problem_id`、`material_id`、`fingerprint_id`、`knowledge_id`、时间均为模拟值；`kb_id`、标题、URL 为公开知识库实际值。没有真实凭据、Flag 或工程内容。

```json
{
  "id": "fpr_sim_0001",
  "problem_id": "p_sim_0001",
  "material_id": "mat_sim_0001",
  "kind": "initial",
  "task_id": null,
  "attempt_id": null,
  "status": "ok",
  "backend": "hybrid:local-model:baton-ctf-qwen3-embedding-0.6b",
  "candidates": [
    {
      "kb_id": "ctfwiki:misc/prefix",
      "title": "取证隐写前置技术：file/strings/binwalk 与 Python struct 操作",
      "score": 0.61,
      "source": "https://ctf-wiki.org/misc/prefix/",
      "excerpt": "大部分的 CTF 比赛中，取证及隐写两者密不可分……",
      "material_version_id": "mat_sim_0001",
      "matched_fields": ["local-model", "hybrid:both"]
    }
  ],
  "error": null,
  "query_json": null,
  "created_at": "2026-12-22T08:00:00Z"
}
```

对应的 State 变更记录结构示例：

```json
{
  "id": "chg_sim_0001",
  "problem_id": "p_sim_0001",
  "change_seq": 7,
  "change_set_id": "chs_sim_0001",
  "at": "2026-12-22T08:05:00Z",
  "actor_type": "model",
  "actor_id": "workflow",
  "component": "workflow",
  "entity_type": "knowledge",
  "entity_id": "kn_sim_0001",
  "change_type": "knowledge_added",
  "before_ref": null,
  "after_ref": "knowledge:kn_sim_0001@r1",
  "reason_code": "knowledge_added",
  "reason": null,
  "evidence_refs": ["fingerprint:fpr_sim_0001"],
  "request_id": null,
  "run_id": "run_sim_0001",
  "format_version": 1,
  "event_seq": null,
  "migration_batch": null
}
```

**读法**：这条 State 记录把“指纹 `fpr_sim_0001`”作为 provenance 引用，但没有保存 `kb_id`、KB revision 或内容哈希；因此无法仅凭 `change_seq=7` 还原当时引用的 KB 条目版本。`[代码][推断]`

### 8.5 结论

- **能追溯“某次指纹检索返回了哪些候选”**，因为 `fingerprints.candidates_json` 保存了快照。
- **不能追溯“某条 KB 知识在展示时是哪一版”**，因为没有 revision/内容哈希。
- **不能可靠区分“展示”与“被判断引用”**，因为上下文构造不落库，知识证据也没有 `kb_id`。
- **旧引用不能保证可解析**，KB 原地修改/删除后，`kb_id` 仍指向当前/不存在的条目；State 旧 revision 可读，但证据目标可能已变。
- **存在重复计算同一证据的可能**：`sources` 按 URL 合并、按 kind 计数；同一 report 的派生指纹与 report 本身可分别作为 evidence。

---

## 9. Knowledge Base 与 Baton State V2 的关系（重点）

### 9.1 八个对象的真实情况

| 对象 | 是否已存在 | 当前实际用途 | 谁可以写入 | 是否有独立版本 | 是否与外部 KB 共享数据 | 同名/近名但语义不同 |
| --- | --- | --- | --- | --- | --- | --- |
| `project_revisions` | 是 | 工程定义每次修改的不可变版本；当前指针是 `problems.target_revision` | `update_target`、`create_problem`/迁移（部分字段无写入 API） | 有 `revision` | 否 | `problems.target_revision` 是当前指针；`revision` 是历史行；两者需同值 |
| `knowledge_items` | 是 | 每题目知识身份/当前投影 | Store（模型/人工核验/迁移） | 有 `head_revision` 指针 | 否 | 外部 KB 的“knowledge item”是完全不同的 JSONL 对象 |
| `knowledge_revisions` | 是 | 知识正文、性质、核验、生命周期、项目版本、材料范围 | Store | 有 `revision` | 否 | 外部 KB 没有 revision；State `revision` 是整数版本 |
| `knowledge_evidence` | 是 | 将知识 revision 绑定到同题目证据 | Store | 无自身版本；绑定 `knowledge_revision` | 否 | KB 的 `sources[]` 是来源列表；State 的 evidence 是结构化引用 |
| `state_changes` | 是 | 题目内耐久变更审计 | Engine/Store | 有 `change_seq`/`change_set_id` | 否 | `events` 是可裁剪通知日志；`state_changes` 是耐久历史 |
| `problems.state_json` | 是 | 兼容事实/假设/排除投影 | commit/verify 路径重建 | 无独立版本 | 否 | 不是权威知识表；但仍被读取 |
| `fingerprints` | 是 | 指纹检索候选快照 | Engine/Executor | 无 | 只保存 `kb_id` 快照，不是共享存储 | 外部 KB 的 `fingerprints` 字段是“材料指纹短语”；表是匹配结果 |
| `report_digests` | 是 | 报告摘要缓存 | finalize/backfill | 无 | 否 | 与 KB 无关 |

### 9.2 专项回答

1. **State 中的 `knowledge_items` 是否仅属于当前工程？**
   - **是。** 表以 `problem_id` 外键和查询条件绑定；`load_knowledge_items` 只按 `problem_id` 查。[代码 `src/store.rs:200-216`、`2353-2425`、`4106-4111`]
   - 跨题目证据引用会被拒绝；有测试 `cross_problem_and_missing_evidence_refs_reject_without_partial_writes`。[代码 `src/store.rs:8454-8506`]

2. **外部 KB 的知识能否直接写入 State？**
   - **不能直接写入。** 没有 `import_kb`、没有 `kb_id` 列、没有 KB→knowledge 的 SQL 路径。[代码]
   - 只能由模型在 `DecisionContext` 中看到指纹摘要后，用 `state_updates.add_*` 重新表述；文本是否来自 KB 无法从结构上判断。[代码][推断]

3. **是否已经支持外部知识版本引用？**
   - **不支持。** `FingerprintCandidate`/`fingerprints` 只有 `kb_id`，没有 `kb_revision`/`content_hash`；`knowledge_evidence` 没有 `kb_id`。[代码 `src/types.rs:337-348`；`src/store.rs:78-92`、`247-258`]

4. **是否区分 `context`、`provenance`、`supports`、`contradicts` 等证据关系？**
   - **结构上区分**：`knowledge_evidence.relation` 有 CHECK 四种。[代码 `src/store.rs:254`]
   - **实际写入路径**：
     - `material/report/message/snapshot` → `supports`；
     - `task/fingerprint/candidate/conclusion/run/source/probe/ref` → `provenance`（或 `unresolved`）；
     - 人工 `verify` → 新证据 `supports`；
     - 人工 `dispute/refute` → 新证据 `contradicts`；
     - **`context` 没有任何生产者**。[代码 `src/store.rs:1165-1176`、`2042-2049`]
   - 同一 evidence 可在同一 revision 下同时有 `supports` 与 `contradicts`，因为主键包含 `relation`，且新 revision 会复制旧证据再加入新关系。[代码 `src/store.rs:2074-2080`；测试 `tests/state_v2.rs:650-790`]

5. **外部资料能否被直接标记为已核验的工程事实？**
   - **不能“直接”。** 人工核验要求至少一条同题目、可解析、`relation != provenance`、`source_revision != unresolved` 的证据；`source:`/未知 kind 只能作为 provenance，不能用于核验。[代码 `src/store.rs:2032-2051`]
   - **但存在间接路径：** 人工可以用任意同题目 material/report/message/snapshot 作为支持证据，代码不验证该证据与知识正文的语义对应，也不验证其材料范围；因此外部 KB 文本可以被“用别的项目材料”核验为 `verified`。[代码][推断]
   - 这是当前“项目原始证据才能核验”语义的主要缺口。[推断]

6. **是否需要项目原始证据才能完成人工核验？**
   - **代码要求“同题目可解析证据”，但不要求“原始资料/原始内容匹配”。** `material` 证据会记录 `vN:sha256`；`report` 记录 `attempt_id`；`message`/`snapshot` 记录 `created_at`。没有内容比对、没有 OCR/哈希校验、没有“知识正文必须由该证据推出”的检查。[代码 `src/store.rs:1088-1180`、`2032-2051`]

7. **当前工程判断是否保存依据及其来源版本？**
   - **部分保存。** `conclusions.evidence_json` 保存报告/任务/候选等引用；`decision_runs.plan_json` 保存模型计划；`state_changes.evidence_refs_json` 保存原始引用；`knowledge_evidence.source_revision` 保存证据目标快照。[代码 `src/engine/rounds.rs:1784-1800`、`2170-2200`；`src/store.rs:1410-1437`]
   - **没有保存**“本次判断引用了哪条外部 KB 的哪个 revision”；`DecisionContext` 的展示/使用不落库。[代码]

8. **旧版兼容写入路径是否仍然存在？**
   - **存在。** `state_updates` 缺失时，`sync_knowledge_from_lists_tx` 把 `facts/assumptions/excluded` 当 add-only 提议；`KnowledgeActor::legacy` 设 `strict_evidence=false`；`problems.state_json` 仍被 `DecisionContext` 直接读取。[代码 `src/engine/rounds.rs:2065-2138`；`src/store.rs:1393-1397`、`2319-2351`；`src/engine/rounds.rs:1630-1634`]
   - 兼容路径不会把缺失项标为 superseded，也不会重新激活已撤回项；但**不要求事实有证据**（legacy actor 的非严格解析会忽略无效/缺失 refs，`add_knowledge_item_tx` 本身不强制 refs 非空）。[代码 `src/store.rs:1738-1755`、`2319-2351`]

### 9.3 Knowledge Base 与 State Knowledge 是否具有清晰、独立的数据边界

**结论：存储边界清晰，契约边界不完整。**

清晰的部分：

- 外部 KB 是全局 JSONL；State 是每题目 SQLite。[代码]
- 外部 KB ID（`ctfwiki:`/`ctfskill:`）与 State ID（`kn_`）不同。[代码/数据]
- 外部 KB 没有运行时写路径；State 知识不由 KB 构建脚本写入。[代码]
- State 知识有版本/核验/证据；外部 KB 没有。[代码]

不完整的部分：

- 没有共享 ID / 映射表；`fingerprints` 只有 `kb_id` 快照。[代码]
- 没有 `kb_revision`/`content_hash`；无法把 State 引用解析到 KB 历史版本。[代码]
- 没有“来源类型/来源可信度/是否外部知识”字段；进入 State 后，外部 KB 文本与项目观察文本在结构上不可区分。[代码]
- 人工核验不要求证据与正文语义匹配，外部文本可被间接核验。[代码/推断]
- 旧版兼容路径仍可无证据添加事实。[代码]

因此，**当前不能仅凭数据结构回答“这条 State 事实来自哪条 KB 的哪个版本”**；只能通过 `fingerprints` 快照和文本相似性做人工推断。[推断]

---

## 10. 历史工程与知识归档

### 10.1 能力检查

| 能力 | 现状 | 证据 |
| --- | --- | --- |
| 历史工程归档 | **不存在** | HTTP 路由只有创建/读取/消息/目标/材料/控制/重试/快照/候选/核验/事件/历史/总览/工程版本；无归档接口。[代码 `src/http.rs:137-181`] |
| 工程数据导出 | **不存在** | 只有 `tools/export` 导出工具配置，不是工程数据。[代码 `src/http.rs:79-83`] |
| 人工总结 | **部分** | `conclusions` 保存每轮结论；不是面向历史的总结/归档。[代码 `src/store.rs:185-198`] |
| 知识条目导入/导出 | **外部 KB 无运行时 API**；离线脚本可重建 | `[代码]` |
| 内部资料审核 | **不存在** | 外部 KB 无审核字段/流程；State 只有单条知识人工核验。[代码] |
| 内部知识发布 | **不存在** | 没有“工程知识 → 全局 KB”的路径。[代码] |
| 跨工程数据访问 | **不存在**（外部 KB 全局共享除外） | State 表按 `problem_id` 隔离；跨题证据被拒绝。[代码] |
| 内容脱敏 | **部分** | KB 构建用正则脱敏；外发用 `privacy::sanitize_text`；无人工复核。[代码 `kb_common.py:190-235`；`src/privacy.rs:44-90`] |
| 来源授权与共享限制 | **仅许可证字段** | `license` 记录，但没有授权/使用范围/分享限制字段。[代码/数据] |
| 撤销共享 | **不存在** | 没有共享状态/撤销 API；材料有 `share_allowed`，但 KB 没有。[代码] |
| 历史来源追溯 | **部分** | `source_commit` + URL；无条目 revision/hash；State 有 revision 但无 KB 链接。[代码] |

### 10.2 专项回答

1. **工程中的私有内容是否可能意外进入共享知识库？**
   - **当前没有自动路径。** KB 构建脚本只读取两个公开 GitHub 仓库，不读 `baton.db`/报告/材料。[代码]
   - **但配置层可把任意 JSONL 当作 KB**：`kb_path` 是任意路径；若用户把它指向包含私有内容的 JSONL，且 `mode=embedding` 指向远程端点，KB 条目会被发送出去（仅做密钥/Flag/私有标记正则脱敏）。这不是“自动进入”，但属于可配置的披露面。[代码 `src/config_api.rs:855-860`；`src/fingerprint/embedding.rs:190-202`]
   - **没有“经人工审核后发布通用工程知识”的能力。** 没有内部知识导入/审核/发布表或 API。[代码]

2. **是否具备经过人工审核后发布通用工程知识的能力？**
   - **不具备。** State 人工核验只影响当前题目的知识 `verification`，不会写入全局 KB；外部 KB 构建没有审核步骤。[代码]

3. **是否存在未经确认的自动跨工程记忆共享？**
   - **不存在。** 没有从工程 A 读取知识并写入工程 B/全局 KB 的代码；外部 KB 是静态文件。[代码]
   - 但**外部 KB 本身对所有工程共享**，这是设计使然，不是“工程记忆共享”。[代码]

4. **原工程删除后，内部知识来源如何处理？**
   - **当前没有“内部知识来源”对象，也没有工程删除 API。** `knowledge_items` 随 `problems` 级联删除（若直接删 DB 行）；外部 KB 没有工程 ID，不受影响。[代码 `src/store.rs:200-258`]
   - 因此这个问题在当前实现中**无法回答**；只有直接 SQL 删除才会触发级联，且没有归档/tombstone。[代码]

---

## 11. 数据一致性与安全边界

### 11.1 检查表

| 项 | 现状 | 证据 |
| --- | --- | --- |
| 数据库事务边界 | **较好**：单连接 `Mutex<Connection>`，`with_tx` 一事务提交并通知；知识/任务/报告/事件/用量多在同一个 commit 事务 | `src/store.rs:3343-3372`；`src/engine/rounds.rs:1784-2320` |
| 文件与数据库一致性 | **外部 KB 不在数据库事务内**；KB/索引/meta 是多文件写入，逐文件原子但非整组原子 | `kb_common.py:117-143`；`build_index.py:145-212` |
| 并发读写 | DB 单连接串行化；KB 缓存用 `Mutex`；KB 文件原地替换不刷新缓存 | `src/fingerprint/local.rs:99-114`；`local_model.rs:129-155` |
| 中断恢复 | DB 迁移事务回滚 + `user_version`；构建脚本 checkpoint；索引 temp+rename | `src/store.rs:3294-3306`；`scripts/knowledge/README.md`；`build_index.py:149-167` |
| 数据迁移机制 | DB 有 0→1 事务迁移、外键检查、失败回滚；KB 没有迁移器 | `src/store.rs:584-704`；`[数据]` |
| 数据库结构版本 | `PRAGMA user_version=1`；高于当前版本只读 | `src/store.rs:563-565`、`3269-3293` |
| KB/索引结构版本 | `kb_stats.schema_version=1`、`embeddings.meta.index_version=1`，但运行时都不校验 | `data/knowledge/kb_stats.json:2`；`embeddings.meta.json:2`；`local.rs:139-233`；`local_model.rs:47-108` |
| 索引及缓存重建 | 手动运行 `build_index.py`；无运行时自动重建 | `scripts/fingerprint/README.md` |
| 更新失败后的回滚 | DB 有事务回滚；KB 多文件更新没有整体回滚 | `src/store.rs:3343-3372`；`[代码]` |
| 身份认证与授权 | **无用户认证**；仅本机回环 Host + 跨站写请求拦截 | `src/http.rs:252-315` |
| 私有内容隔离 | State 按 `problem_id` 隔离；外部 KB 全局；外发走 `SharePolicy` 正则脱敏 | `src/store.rs:200-258`；`src/privacy.rs:44-90` |
| 日志及摘要脱敏 | 外发/决策上下文使用 `sanitize_text`；提供 `sanitize_for_log`，但未确认所有日志调用都经过它；KB 构建使用 `redact_sensitive`；均为正则 | `src/privacy.rs:44-105`；`kb_common.py:190-235` |
| 外部文档是否视为不可信输入 | **提示词层视为不可信**；代码不执行文档指令 | `src/workflow/llm.rs:32`、`45-46`、`51`；`qwen_enrich.py:41-43` |
| 外部文档指令是否可能被误解释 | 提示词明确禁止；但摘要/关键词/指纹由模型生成，模型仍可能被源文档影响；没有代码级指令过滤 | `qwen_enrich.py:41-64`；`[推断]` |

### 11.2 关键细节

1. **事务边界**：`Store::with_tx` 在同一个 `Mutex<Connection>` 上开启事务；提交成功后才 `notify()`。知识新增/证据/变更历史/兼容投影在同一事务内；`commit_round_tx` 同时处理报告处理标记、任务、知识、结论、事件、用量。[代码 `src/store.rs:3343-3372`；`src/engine/rounds.rs:1784-2320`]
2. **跨文件一致性**：外部 KB 与 State 不在同一事务；KB 文件替换不会通知运行中的 `FingerprintService`；索引与 meta 分开写，索引先 `os.replace`，meta 后写。[代码 `build_index.py:149-212`]
3. **并发**：DB 写串行；KB 读取缓存无 mtime；多个题目共享同一个 `FingerprintService`，缓存是全局的。[代码]
4. **迁移**：`migrate_to_v1` 在同一事务中执行 `SCHEMA`、列添加、回填、证据重建、`migration_anomalies`、`report_digests`、`state_changes`；完成后 `pragma_foreign_key_check` 和 `user_version`。[代码 `src/store.rs:584-704`、`3294-3306`]
5. **只读保护**：未来版本 DB 以 `SQLITE_OPEN_READ_ONLY` 打开，`with_tx` 直接返回 `schema_version_unsupported`。[代码 `src/store.rs:3269-3293`、`3343-3356`]
6. **安全边界**：`local_request_guard` 只允许 Host 为 `localhost/127.0.0.1/::1`；写请求拒绝非本机 Origin 和非 `same-origin/none` 的 `Sec-Fetch-Site`；没有 token/角色/多用户。[代码 `src/http.rs:252-315`]
7. **脱敏**：`sanitize_text` 处理私有标记、Bearer/sk-/AKIA/GitHub/Slack/PEM/token=... 和候选 Flag；KB 构建的 `redact_sensitive` 类似。两者都不做通用 PII/邮箱/手机号/内部域名识别。[代码 `src/privacy.rs:18-90`；`kb_common.py:190-235`]
8. **不可信输入**：Workflow 系统提示明确把 materials/reports/messages/fingerprints/conflicts/sources 视为不可信数据，指纹/冲突/来源只是只读参考。[代码 `src/workflow/llm.rs:32`、`45-46`、`51`、`98`、`102`、`104`]
9. **指令注入**：提示词层面有防护；没有结构化内容过滤/隔离标签；“模型生成的 KB 摘要”仍可能携带源文档的诱导内容。[代码/推断]

---

## 12. 现有测试与评估能力

> 本节只报告仓库内已有测试**代码与记录**；本次审计未运行 `cargo test`，因此不声称这些测试当前通过。

### 12.1 覆盖矩阵

| 能力 | 覆盖状态 | 测试位置/证据 | 说明 |
| --- | --- | --- | --- |
| 知识导入（构建） | **没有测试** | 无 `scripts/knowledge` 测试；只有手工脚本/README | 512 条构建没有自动化回归 |
| 重复知识处理（读取端） | **已有自动化测试** | `src/fingerprint/tests.rs:635-720`（重复 ID、坏 JSON、空 source、无效 UTF-8） | 读取端严格失败；构建端重复 ID 校验无测试 |
| 重复知识处理（State） | **已有自动化测试** | `src/store.rs:8085-8142`（精确文本身份）；`8035-8084`（legacy add-only） | 精确同文本 + 同项目版本 + 同材料范围复用 |
| 数据更新/修订 | **已有自动化测试** | `src/store.rs:8143-8218`（批失败回滚）；`8328-8453`（retract/supersede）；`tests/state_v2.rs:650-800`（人工核验） | 版本、证据、投影、历史 |
| 版本兼容/旧路径 | **已有自动化测试** | `tests/state_v2.rs:25-188`（state_updates 边界）；`tests/state_passing.rs:24-192`；`src/store.rs:8675-8756`（迁移基线） | legacy 列表与显式 state_updates |
| 引用完整性 | **已有自动化测试** | `src/store.rs:8454-8506`（跨题/缺失证据拒绝）；`8219-8327`（材料版本隔离） | 同题目 + 证据可解析 |
| 历史恢复 | **部分/间接** | `src/store.rs:8675-8756`（迁移后重开不重复）；`8757-8796`（迁移失败回滚重试）；`8955-8980`（未来版本只读） | 没有“旧知识 revision 恢复为 head”的测试/功能 |
| 知识撤回 | **已有自动化测试** | `src/store.rs:8328-8453`；`tests/state_v2.rs:650-800` | retract/supersede/人工 dispute |
| 权限隔离 | **已有自动化测试** | `tests/state_v2.rs:435-549`（Host/Origin、权限、无隐式分享升级）；`tests/m2_recovery.rs:760-900`（跨题快照拒绝） | 本机回环边界；无用户认证 |
| 内容脱敏 | **已有自动化测试** | `src/privacy.rs:122-145`；`src/fingerprint/tests.rs:1871-2041`（不发送未分享内容/秘密、KB 条目脱敏） | 正则脱敏；KB 构建脱敏无测试 |
| 跨工程隔离 | **已有自动化测试** | `src/store.rs:8454-8506`；`tests/m2_recovery.rs:760-900`；`tests/state_v2.rs:435-549` | State/快照；外部 KB 全局共享 |
| 模型不可用 | **已有自动化测试** | `src/fingerprint/tests.rs:1610-1641`（超时）；`1642-1688`（HTTP 错误）；`1803-1842`（网络错误）；`2531-2569`（未配置） | 无静默回退 |
| 索引损坏 | **已有自动化测试** | `src/fingerprint/tests.rs:2570-2709`（缺失/坏 JSONL/重复/Dim/模型不匹配/未知 KB ID） | 覆盖较全；不校验 KB 内容哈希 |
| 数据迁移 | **已有自动化测试** | `src/store.rs:8675-8796`；`8955-8980` | 事务、回滚、只读、基线、异常 |
| State 五问总览 | **已有自动化测试** | `tests/state_v2.rs:25-188`；`650-800` | 覆盖 partial/complete/未决 |
| 项目版本前置条件 | **已有自动化测试** | `tests/state_v2.rs:189-290` | 目标更新/历史保留 |
| KB revision/生命周期 | **没有测试** | 无 | 功能也不存在 |
| KB 索引版本绑定 | **没有测试** | 无 | 只校验 model/ID/维度 |
| 模型训练/评测复现 | **仅人工记录** | `scripts/fingerprint/results/eval_report.md`、`eval_metrics.json`、`train_log` | 未纳入 `cargo test` |
| M1/M2/V1 | **已有测试代码，本次未运行** | `tests/m2_*.rs`、`tests/ec*.rs`、`docs/ACCEPTANCE.md` | 本次审计未执行 |

### 12.2 测试缺口

- 512 条新 KB 没有 Rust/脚本自动化测试；现有 KB 测试只覆盖 16 条旧库（`src/fingerprint/tests.rs:529-720`）。
- 外部 KB 的构建去重/脱敏/许可证/ID 稳定性没有测试。
- KB 条目 revision、审核、撤回、归档、删除没有测试（功能也不存在）。
- KB 与索引的内容哈希一致性没有测试。
- State 知识历史/证据的 HTTP 接口没有测试（因为未暴露）。
- “证据是否真正支持知识正文/材料范围”没有测试。
- “同一 evidence 同时 supports/contradicts”没有断言。
- “目标更新后 `state_json` 是否仍含旧工程事实”没有断言。
- “旧知识 revision 恢复为 head”没有测试（无功能）。
- 模型不可用时的 fusion 行为有测试（错误不回退），但 `local_model` 服务被自动拉起/停止的生命周期测试主要在 `src/embedding_service.rs:257-288`，未覆盖真实模型加载。

### 12.3 已有评测记录

| 指标 | 微调模型 | 基座 | 关键词基线 | TF-IDF |
| --- | ---: | ---: | ---: | ---: |
| test Top-1 | 55.6% | 36.3% | 68.5% | 54.1% |
| test Top-3 | 70.5% | 49.3% | 79.0% | 66.8% |
| test Top-5 | 74.2% | 54.1% | 83.3% | 71.3% |
| test MRR | 0.6425 | 0.4512 | 0.7563 | 0.6266 |

来源：`scripts/fingerprint/results/eval_report.md:19-32`。`[记录]`

**注意**：在这份评测里，关键词基线的 test Top-1 高于微调模型；`baton.example.toml:145-147` 注释声称 fusion=true 时 test Top-1 77.5%、Top-3 92.7%、MRR 0.854，但该结果没有对应的 `eval_report.md`/`eval_metrics.json` 记录，无法从仓库内文件复核。[记录/无法确认]

---

## 13. 现有架构与拟议 Knowledge Base V2 的差异

> 本节只描述差距，不提出实施设计。拟议的六个领域被视为逻辑边界，不假设每个领域都需要独立表或服务。

### 13.1 Knowledge（知识实体）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | 部分：外部 KB 有 512 个条目；State 有 per-project 知识身份 |
| 可直接复用 | `ctf_kb.jsonl` + `KbEntry` 解析；`knowledge_items/knowledge_revisions`；`FingerprintCandidate` |
| 仅部分实现 | State 有 lifecycle/verification；外部 KB 没有；两边没有共享实体 ID |
| 缺少字段 | 外部 KB：revision、status、trust、scope、content hash、author；State：来源类型、KB 链接 |
| 语义冲突 | `knowledge_items` 表 vs 外部 KB 条目；`kind` vs `nature`；`confidence` vs `score` vs `verification` |
| 兼容负担 | 新增 JSONL 字段会被 Rust 忽略；要用必须改 `RawKbEntry`/`KbEntry`；State 新列需要迁移 |
| 可能影响现有数据 | 改 ID 规则会使旧 `fingerprints.kb_id` 失效；重建索引；旧 KB 16 条/512 条默认值 |

### 13.2 Source（知识来源）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | 部分：KB 有 `source/sources/source_repo/source_path/source_commit/license/generated_by/updated_at`；State 有 evidence kind/id/source_revision |
| 可直接复用 | `sources_lock.json`、`source_commit`、`license`、`knowledge_evidence` |
| 仅部分实现 | 来源是条目字段，不是独立实体；没有授权/审核/可信度；`sources[]` 运行时被忽略 |
| 缺少字段 | 作者/组织、发布时间、采集时间、内容 hash、许可证适用范围、授权记录、共享限制、撤销、可信度、最后核验时间 |
| 语义冲突 | `source` 单数 vs `sources[]`；`source_revision` 是异质字符串；`source` evidence kind 解析为 unresolved |
| 兼容负担 | 把来源独立成表需要从 512 条回填；旧条目没有 author/hash；运行时解析器要改 |
| 可能影响现有数据 | 许可证/署名；旧引用；索引输入文本 |

### 13.3 Revision（知识版本）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | State 已具备；外部 KB 不具备 |
| 可直接复用 | `knowledge_revisions` 模式；`source_commit` 作为粗粒度版本 |
| 仅部分实现 | 外部 KB 只有构建时间/仓库 commit，没有条目 revision/diff |
| 缺少字段 | 条目 revision、previous revision、content hash、变更原因/操作者、不可变历史 |
| 语义冲突 | `knowledge_revision` 整数 vs 外部无 revision；`updated_at` 是构建时间不是内容变更时间 |
| 兼容负担 | JSONL 加 revision；索引 key 要含 revision；`fingerprints` 要加 revision；旧行 null |
| 可能影响现有数据 | 重建索引；旧指纹；训练数据版本 |

### 13.4 Validation（知识核验）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | State 有人工 verify/dispute/refute；外部 KB 没有 |
| 可直接复用 | `verification` 枚举、`knowledge_evidence`、人工核验 HTTP 入口 |
| 仅部分实现 | 证据只要求同题目可解析，不要求内容对应/材料范围；没有审核人角色/时间/过期 |
| 缺少字段 | 外部 KB 的核验状态、审核人、审核时间、依据、范围、有效期、争议/证伪记录、来源权威性 |
| 语义冲突 | `verification` 是人工裁定；`confidence` 是模型自评；`score` 是检索相关性 |
| 兼容负担 | 外部 KB 加 validation 字段；State 的 per-project 核验不能直接当全局 KB 核验 |
| 可能影响现有数据 | 旧条目未核验；人工核验语义；许可证/审核记录 |

### 13.5 Reference（知识引用）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | 部分：`fingerprints` 快照；State evidence；`state_changes` |
| 可直接复用 | `candidates_json`、`knowledge_evidence`、`state_changes` |
| 仅部分实现 | 能保存“检索结果”，不能保存“展示/被判断引用”；没有 KB revision |
| 缺少字段 | `kb_id + kb_revision`、引用时间、引用者/工程、展示/引用标记、截断标记、失效标记、引用上下文 |
| 语义冲突 | `kb_id` 只在快照；`source` evidence 不是 KB；`material_version_id` 是 material id |
| 兼容负担 | 旧 `fingerprints` 无 revision；新增字段/nullable；索引 key |
| 可能影响现有数据 | 旧引用无法回填 revision；历史审计 |

### 13.6 Governance（知识治理）

| 维度 | 现状 |
| --- | --- |
| 当前是否具备 | 基本没有；仅 State 的 per-project 审计/核验 |
| 可直接复用 | `state_changes` 的 actor/reason/change_set 模式；本机回环安全边界；配置 |
| 仅部分实现 | 许可证字段、正则脱敏、来源 commit 锁定；没有审批/发布/撤回/共享撤销 |
| 缺少字段 | 所有者、角色、授权、审核流程、发布批准、共享/撤销、保留期、删除 tombstone、跨工程访问策略、全局审计 |
| 语义冲突 | `state_changes` 是题目域（`problem_id NOT NULL`），不能直接承载全局 KB 变更；没有全局 audit 表 |
| 兼容负担 | 需要全局表或系统级作用域；不能复用 `state_changes` 而不改 schema |
| 可能影响现有数据 | 新迁移；现有 KB 条目没有治理记录；许可证合规 |

### 13.7 汇总

| 领域 | 可直接复用 | 主要缺口 | 兼容/数据影响 |
| --- | --- | --- | --- |
| Knowledge | JSONL 条目、State 知识表、候选结构 | 共享 ID、revision、统一状态/来源类型 | 改 ID/索引/旧指纹 |
| Source | source/repo/commit/license、evidence | 独立来源实体、授权、审核、hash、可信度 | 回填 512 条、运行时解析器 |
| Revision | State revision 模式 | 外部 KB revision、历史正文、恢复 | 索引 key、旧指纹、训练数据 |
| Validation | verification 枚举、人工核验 | 内容对应、范围、审核人、过期、全局核验 | 旧条目未核验、语义分离 |
| Reference | fingerprints 快照、evidence、state_changes | kb revision、展示/引用区分、失效 | 旧引用无 revision |
| Governance | state_changes 模式、回环边界 | 全局审计、审批、共享/撤销、保留 | 新全局表/迁移 |

**总体判断**：现有实现已经具备“State 侧知识版本化”的基础，但外部 KB 仍是“离线文件 + 覆盖式构建”。V2 若要求“知识实体、来源、版本、核验、引用、治理”六个领域形成闭环，需要新增的主要不是检索算法，而是**外部 KB 的版本化、来源治理和 State 引用契约**。[推断]

---

## 14. 风险清单

> 级别定义沿用任务要求：P0 可能造成数据丢失、错误覆盖、知识污染、越权披露或历史不可恢复；P1 可能造成数据不一致、引用错误、职责混乱或维护成本过高；P2 为命名、结构、可维护性、扩展性问题。
> “测试覆盖”只指仓库内已有测试代码，不表示本次已运行。

### 14.1 P0

| 编号 | 问题 | 代码位置 | 当前行为与产生条件 | 可能影响 | 测试覆盖 |
| --- | --- | --- | --- | --- | --- |
| P0-1 | 未核验内容可以“事实”身份进入兼容投影和决策上下文；证据可以只是 provenance 或 legacy 无证据 | `src/workflow/validate.rs:333-424`；`src/store.rs:1080-1180`、`1738-1884`、`2437-2475`；`src/engine/rounds.rs:1630-1640`、`2126-2138` | 模型 `add_facts` 的 `evidence_refs` 只要求非空；`fingerprint:<id>` 解析为 `provenance`；legacy 列表路径 `strict_evidence=false` 且不强制 refs；投影只排除 disputed/refuted，不排除 unverified；`DecisionContext.state` 仍读 `problems.state_json`。触发条件：模型把指纹摘要/外部 KB 文本写成 fact，或旧版计划只给 facts 列表 | 外部 KB 摘要被下游主模型当作“事实”；知识污染；错误任务决策；人工核验前的“事实”与已核验事实在 `state.facts` 中不可区分 | 无专门测试；`tests/state_v2.rs:25-188` 用 material 证据；`tests/state_passing.rs` 用 report 证据 |
| P0-2 | 人工核验不校验证据与知识正文/材料范围的对应关系 | `src/store.rs:2032-2051`、`2052-2093`；`src/engine/actions.rs:2609-2720` | `valid_support` 只要求同题目、可解析、`relation != provenance`、`source_revision != unresolved`；不比较正文，不检查证据材料是否属于 `material_scope`；核验 revision 会复制旧 `material_scope`，新证据只加关系。触发条件：人工对外部 KB 文本使用任意同题目 material/report 核验 | 外部文本可被“别的项目材料”标记为 verified；错误核验；审计无法证明证据支持正文 | `src/store.rs:8797-8954` 覆盖缺证据/模型覆盖，不覆盖“证据不匹配正文/范围” |
| P0-3 | 外部 KB 引用没有 revision/内容哈希，KB 原地修改后历史引用不可还原 | `src/types.rs:337-348`；`src/store.rs:78-92`、`3896-3955`；`src/fingerprint/local.rs:44-64`；`data/knowledge/embeddings.meta.json:18` | `fingerprints.candidates_json` 只存 `kb_id` + title/source/excerpt/score 快照；Rust 不读 `embeddings.meta.kb_sha256`；KB 条目没有 revision/content_hash。触发条件：同一 `id` 的 KB 正文被重建覆盖，或条目被删除 | 旧工程引用无法解析到当时版本；错误归属；审计/复现失败；旧快照只有局部内容 | 无；`local_model_index_errors` 只测索引 ID 存在性，不测内容版本 |

### 14.2 P1

| 编号 | 问题 | 代码位置 | 当前行为与产生条件 | 可能影响 | 测试覆盖 |
| --- | --- | --- | --- | --- | --- |
| P1-1 | 目标更新后 `problems.state_json` 不重建，旧工程事实仍被读取 | `src/engine/actions.rs:1848-1905`；`src/store.rs:2437-2475`、`4546-4552`；`src/engine/rounds.rs:1630-1634` | `update_target` 只改 `target/target_revision` 并插入 `project_revisions`，不调用 `rebuild_state_projection_tx`；投影过滤只在 commit/verify 时发生；`DecisionContext.state` 直接读 `problems.state_json`。触发条件：等待中改目标，下一轮决策 | 新目标下仍把旧工程 revision 的事实作为 `state.facts` 输入；错误决策；与 `knowledge` 区的 `project_revision` 过滤不一致 | `tests/state_v2.rs:189-290` 测项目版本前置/历史，未断言 `state_json` 过滤 |
| P1-2 | KB/索引缓存只按路径失效，不感知文件内容变化 | `src/fingerprint/local.rs:99-114`；`src/fingerprint/local_model.rs:129-155`；`src/fingerprint/mod.rs:176-180` | 缓存键是 `PathBuf`；同路径文件替换后仍返回旧解析结果，直到 `reconfigure`/重启。触发条件：运维替换 `ctf_kb.jsonl`/`embeddings.jsonl` 但不改配置 | 运行时使用旧 KB/旧向量；与磁盘状态不一致；检索错误 | `src/fingerprint/tests.rs:3136-3160` 测“reconfigure 前缓存”，未测文件替换 |
| P1-3 | 训练/数据集/索引/KB 的哈希链不一致，且运行时不校验内容哈希 | `data/knowledge/fp_dataset_meta.json:6`；`models/fingerprint/qwen3-embedding-0.6b-ctf/training_config.json:13`；`data/knowledge/embeddings.meta.json:18`；`src/fingerprint/local_model.rs:172-182`、`312-333` | `fp_dataset_meta` 记录 `04f8689d...`，当前 KB/训练/索引 meta 记录 `a9a01b44...`；Rust 只校验 model 字符串、索引 ID 存在、维度。触发条件：KB/索引/模型独立更新 | 无法确认训练数据与当前 KB 是同一版本；索引可能对同 ID 新正文使用旧向量；评测不可复现 | 无内容哈希测试；`local_model_index_errors` 只测 model/ID/维度 |
| P1-4 | 运行时丢弃外部 KB 的治理字段 | `src/fingerprint/local.rs:56-64`、`139-233`；`src/fingerprint/embedding.rs:190-202` | `RawKbEntry` 只解析六字段；`source_commit/license/generated_by/sources/category/...` 不进入运行时；候选只带 `source/excerpt`。触发条件：使用 512 条 KB | 运行时无法展示/校验许可证、上游版本、生成方式；治理只在离线文件层 | 无 512 条运行时测试 |
| P1-5 | KB 删除/重建没有 tombstone/失效标记，旧引用悬空 | `scripts/knowledge/build_kb.py:571-700`；`src/store.rs:3896-3955`；`src/fingerprint/local_model.rs:312-333` | 条目消失后，旧 `fingerprints.candidates_json` 仍保存 `kb_id`；若索引未重建，`local_model` 报“索引引用不存在的知识库条目”；若索引重建，旧引用可能匹配新条目/无匹配。触发条件：删除/重命名源路径 | 旧引用不可解析；历史展示错误；无法判断“已撤回”还是“从未存在” | 无 |
| P1-6 | 外部 KB 没有审核/授权/发布流程；许可证只在文件里 | `scripts/knowledge/build_kb.py:571-700`；`data/knowledge/README.md:35-44`；`Cargo.toml:6` | 构建直接合并模型/脚本字段；没有 reviewer/approval；仓库包许可证 MIT，KB 含 CC-BY-NC-SA 内容；没有运行时/构建时的授权检查。触发条件：发布或商业使用 | 内容质量/合规风险；无法回答“谁批准了这条知识”；NC/SA 条款与仓库许可证关系未表达 | 无 |
| P1-7 | `kb_path` 可指向任意 JSONL；`embedding` 模式会把 KB 条目发往远端 | `src/config_api.rs:855-860`；`src/config.rs:1576-1585`；`src/fingerprint/embedding.rs:190-202`；`src/privacy.rs:44-90` | `kb_path` 只校验非空；`embedding` 模式把 `kb_embedding_text` 拼入请求；脱敏只覆盖密钥/Flag/私有标记，不覆盖一般隐私/内部文本。触发条件：用户把私有 JSONL 配成 KB 且指向远程端点 | 私有内容越权披露；许可证/合规风险 | `src/fingerprint/tests.rs:1871-2041` 测共享策略/秘密，不测任意私有 JSONL |
| P1-8 | 证据关系语义不完整：`context` 无生产者；`source_revision` 异质 | `src/store.rs:254`、`1088-1180`、`1165-1176`、`2042-2049` | material/report/message/snapshot→supports；其余→provenance；verify→supports；dispute/refute→contradicts；`context` 永不产生；source_revision 随 kind 变化。触发条件：UI/模型/审计把 relation/source_revision 当统一强度/版本 | 误判证据强度；无法统一比较；API 消费者可能把 provenance 当支持 | 迁移测试断言 provenance；无 context/异构语义测试 |
| P1-9 | 同一 evidence 可在同一 revision 同时 supports 与 contradicts | `src/store.rs:2074-2080`；`src/store.rs:247-258` | 新 revision 先复制旧证据（可能 supports），再插入新证据（dispute 时 contradicts）；主键含 `relation`，允许同一 evidence 两种关系。触发条件：先 verify 再 dispute 同一材料（现有测试即如此） | 证据集自相矛盾；核验/统计/展示无法判断；审计记录可被质疑 | `tests/state_v2.rs:650-800` 触发但未断言 absence |
| P1-10 | 知识历史/证据没有 HTTP；没有恢复/重新激活流程 | `src/store.rs:4245-4333`；`src/http.rs:137-181`；`src/store.rs:1878-1883` | `list_knowledge_revisions`/`list_knowledge_evidence_revision` 只被测试调用；HTTP 只有当前状态；`knowledge_reactivation_required` 错误提示“需要显式流程”，但无该流程。触发条件：需要回滚/重新采纳已撤回知识 | 只能直接查 DB；无法在 UI/API 恢复；已撤回精确文本永久不可再添加 | Store 方法在 `src/store.rs:8136-8453` 被测试；无 HTTP/恢复测试 |
| P1-11 | `fingerprints`/`state_changes` 无保留策略，长期增长；`events` 可裁剪 | `src/store.rs:3896-3955`、`961-1001`、`3386-3430` | `fingerprints` 每次初筛/报告/任务可插入；`state_changes` 每次知识/任务/状态变更追加；没有归档/清理/分区。触发条件：长期/大工程 | 数据库增长；查询变慢；备份成本；无历史分层 | 仅 `event_retention_reports_history_expired` 测 events |
| P1-12 | `project_revisions` 的完整定义字段没有写入 API，总览总是 partial | `src/engine/actions.rs:1873-1885`；`src/store.rs:2483-2560`、`2952-3055` | `update_target` 只写 title/objective；scope/constraints/acceptance/stop/flag 从上一版复制或默认 unknown/空；没有 API 设置。触发条件：在现有写入路径下任何工程 | 在现有 API 路径下 `what_to_do` 总是缺字段；工程治理信息无法记录；V2 设计中的 Project 领域只完成“目标版本” | `tests/state_v2.rs:25-188` 明确断言 `partial` |
| P1-13 | `embedding` 与 `local_model` 的 KB 文档表示不一致 | `src/fingerprint/embedding.rs:190-202`；`scripts/fingerprint/common.py:291-360`；`scripts/fingerprint/serve_embeddings.py:9-17` | `kb_embedding_text` 只含 title/summary/keywords/excerpt；`build_kb_text` 还含 fingerprints/category/commands；服务默认给每个输入加 instruction。触发条件：切换模式或把本地服务当 embedding 端点 | 同一 KB/模型在不同模式检索结果不一致；评测不可迁移 | mock 测试只覆盖各自路径；无跨模式一致性测试 |
| P1-14 | 无用户认证/角色；仅本机回环 | `src/http.rs:252-315` | Host 必须 loopback；写请求检查 Origin/Sec-Fetch-Site；无 token/用户/角色。触发条件：本机其他进程/浏览器访问 | 任何本机进程可读/写所有题目、核验知识、改配置；无多用户隔离/审计身份 | `tests/state_v2.rs:435-549` 测边界，不测认证 |
| P1-15 | `nature`/`confidence` 不能表达来源正确性/校准 | `src/store.rs:739-745`；`src/workflow/validate.rs:386-401`；`src/store.rs:1649-1653` | `nature` 由 `kind` 映射，只有 claim/assumption/exclusion 可产生；`confidence` 是调用方给的 high/medium/low，默认 medium，不校准。触发条件：UI/模型把 confidence 当可信度 | 语义误读；无法区分“模型自信”与“人工核验”；observation/conclusion 不可用 | `tests/state_v2.rs` 断言 nature=claim；无 confidence 校准 |
| P1-16 | 材料范围会把 contradicts 证据的材料也算入 | `src/store.rs:1266-1310`、`1493-1518` | `material_scope_for_revision_conn` 选所有 `evidence_kind='material'`，不按 relation 过滤；verify/dispute 新 revision 复制旧证据并加入新证据。触发条件：用材料 B 反驳材料 A 的事实 | 知识适用范围被错误扩大；下游可能把反驳材料当适用材料 | `material_versions_are_isolated...` 测隔离，不测 relation 过滤 |

### 14.3 P2

| 编号 | 问题 | 代码位置 | 当前行为与产生条件 | 影响 | 测试覆盖 |
| --- | --- | --- | --- | --- | --- |
| P2-1 | 命名冲突：`knowledge_items` 表 vs 外部 KB 条目；`source`/`sources`；`material_version_id` 实为 material id；`fingerprints` 字段 vs 表 | `src/store.rs:200-258`；`src/types.rs:337-348`；`data/knowledge` | 同名不同语义，跨模块阅读/API 消费易误判 | 维护成本；错误映射 | 无专门测试 |
| P2-2 | 文档/元数据与实现不一致：`embeddings.meta.doc_text_convention` 声称含 highlights/tags，实际 `build_kb_text` 不含；绝对路径 `/home/<user>/...` | `data/knowledge/embeddings.meta.json:4-8`、`22`；`scripts/fingerprint/common.py:291-360` | 元数据由旧版脚本/环境生成 | 复现/审计误导 | 无 |
| P2-3 | 默认 16 条与 512 条产物并存，demo/测试/示例配置指向不同库 | `src/config.rs:182`；`src/demo.rs:36-40`；`tests/common/mod.rs:41`；`baton.example.toml:138` | 默认运行与示例/产物不一致 | 误以为默认使用 512 条 | 测试使用旧库；无 512 默认测试 |
| P2-4 | KB 解析全有或全无：一行坏 JSON 使整个 KB 失败 | `src/fingerprint/local.rs:139-233` | `parse_kb_str` 遇错即返回 | 可用性；大文件局部损坏导致完全不可用（但避免静默跳过） | `src/fingerprint/tests.rs:635-720` 覆盖严格失败 |
| P2-5 | revision 不可变性无 DB 约束；`material_scope_json` 插入后更新 | `src/store.rs:1439-1491`、`1493-1518` | 无 trigger；scope 在 insert 后 UPDATE | 直接 SQL 可改历史；scope 与 insert 时快照不完全一致 | 事务回滚测试间接覆盖；无不可变约束测试 |
| P2-6 | 未使用字段：`fingerprints.query_json`、`state_changes.event_seq`、`problem_restarts`、索引 `dim` | `src/store.rs:3910`、`945`、`394-397`；`local_model.rs:40-45` | 只定义/恒 null/忽略 | 误导以为已实现 | 无 |
| P2-7 | 截断无标记：`state_json` 每类最多 300；knowledge 上下文最多 60 条/12k 字符；fingerprints 最多 30；KB excerpt 420 | `src/store.rs:2453-2460`；`src/engine/rounds.rs:1458-1515`；`build_kb.py:206-230` | 超过预算静默截断 | 消费者不知道不完整；审计/恢复困难 | `tests/context_compression.rs` 覆盖有界输出；无截断标记断言 |
| P2-8 | 没有内容去重；重复标题/摘录存在 | `scripts/knowledge/build_kb.py:571-700`；`[数据]` | 只校验 ID/关键词 | 冗余；检索竞争；统计偏差 | 无 |
| P2-9 | 模型卡是 PEFT 模板；权重/数据集被忽略 | `models/fingerprint/qwen3-embedding-0.6b-ctf-lora/README.md`；`.gitignore:12-23` | 无正式模型卡/数据卡 | 复现/合规/交接成本 | 无 |
| P2-10 | `generated_by` 是条目级，不能区分字段来源 | `scripts/knowledge/build_kb.py:97-204` | 模型/脚本字段合并 | 无法审计“这段摘要谁生成” | 无 |
| P2-11 | 运行时 `source` 只校验非空，不要求 https；`sources[]` 忽略 | `src/fingerprint/local.rs:139-233`；`build_kb.py:1990-1992` | 构建端要求 https，运行端不要求 | 自定义 KB 可含非 https/不可验证来源 | `tests.rs:635-720` 测空 source，不测 https |
| P2-12 | `serve_embeddings.py` 接受任意非空 `model` 并回显 | `serve_embeddings.py:324-330` | 不校验请求 model 与已加载模型 | 配置错误不报错；版本绑定弱 | 无 |
| P2-13 | `knowledge_items` 的 `kind/status/confidence` 无 CHECK；`knowledge_revisions.kind/confidence` 无 CHECK | `src/store.rs:200-245` | 合法值靠应用层 | 直接 SQL/迁移可写入非法值 | 无 |
| P2-14 | `state_changes` 是题目域（`problem_id NOT NULL`），不能承载全局 KB 治理 | `src/store.rs:278-303` | 无全局作用域 | 未来 KB 审计需新表/系统工程 | 无 |

---

## 15. 无法确认的问题

以下问题无法仅凭当前源码、仓库内数据与配置获得确定答案；本文不补充不存在的设计。

1. **真实模型服务是否可用。** 仓库内有 `serve_embeddings.py` 和模型元数据，但本次未启动服务/未加载权重，无法确认本机或目标环境能否成功推理。
2. **真实数据库内容与真实历史引用。** 本次未读取 `baton-data/baton.db` 的业务行；无法确认生产/本地库中实际 `knowledge_*`、`fingerprints`、`state_changes` 的数量、引用与异常。
3. **训练数据与当前 KB 的内容是否一致。** `fp_dataset_meta` 与训练配置的 KB sha256 不一致；无法判断差异只是 `updated_at`/顺序等元数据，还是条目正文变化。
4. **完整训练/评测能否复现。** 训练数据、权重、基座被 `.gitignore` 忽略；元数据含绝对路径 `/home/<user>/...`；无法从干净 clone 直接复现。
5. **原始文档缓存是否存在。** 本机 `~/.cache/baton/knowledge-sources/` 与 `knowledge-work/` 未找到；无法核对 KB 条目与上游全文的逐字一致性。
6. **512 条是否覆盖实际比赛分布。** 只有 160 条合成评测查询；没有真实赛题材料分布/人工真值。
7. **人工审核/授权记录。** 仓库内没有 reviewer/approval 字段或记录；无法确认组织外部是否另有流程。
8. **许可证法律效果。** 仓库记录 CC-BY-NC-SA-4.0 与 MIT；无法确认商业使用/再分发是否已获授权，本报告不构成法律意见。
9. **生产部署是否使用不同 KB/模型。** 默认配置使用 16 条旧库；无法确认用户实际部署的 `config.toml`/`model_profiles.toml`。
10. **`fp_dataset_meta` 的哈希差异原因。** 无法确认是 KB 正文变化、字段顺序变化、`updated_at` 变化，还是生成脚本版本差异。
11. **模型服务端是否校验模型 ID。** `serve_embeddings.py` 代码接受任意非空 model；无法确认外部 OpenAI 兼容服务的行为。
12. **`sources` 字段在外部消费者中的使用。** Rust 运行时忽略 `sources[]`；无法确认是否有其他工具/脚本读取它。
13. **`problem_restarts` 的预期用途。** 只有 DDL；无调用、无文档说明，无法确认是遗留还是待接入。
14. **`knowledge_revisions.nature` 的 `observation/conclusion` 预期写入路径。** CHECK 允许，但代码无生产者；无法确认是预留还是遗漏。
15. **模型/索引/训练产物的真实构建时间顺序。** 文件 mtime 与元数据 `created_at` 有差异；无法确认是否同一构建批次。
16. **`fusion=true` 的 77.5% 指标来源。** 只在 `baton.example.toml` 注释中记录，没有对应评测产物；无法复核。
17. **日志脱敏覆盖率。** `sanitize_for_log` 存在，但未发现全量调用点；无法确认所有日志路径都经过脱敏。

---

## 附录 A：核心代码位置索引

### A.1 外部 KB 与检索

| 主题 | 位置 |
| --- | --- |
| KB 默认路径/内嵌副本 | `src/fingerprint/local.rs:30-34` |
| `KbEntry` / `RawKbEntry` | `src/fingerprint/local.rs:44-64` |
| KB 加载/缓存/解析 | `src/fingerprint/local.rs:75-233` |
| 关键词打分/候选 | `src/fingerprint/local.rs:365-558` |
| 远程 embedding | `src/fingerprint/embedding.rs:90-202`、`394-520` |
| 本地模型索引 | `src/fingerprint/local_model.rs:26-155`、`172-182`、`240-454` |
| RRF 融合 | `src/fingerprint/fusion.rs:20-140` |
| 服务门面/错误/融合 | `src/fingerprint/mod.rs:154-585` |
| 配置结构/默认值 | `src/config.rs:108-190` |
| 配置 API 校验/热更新 | `src/config_api.rs:849-908`、`1495-1500` |
| 自动拉起嵌入服务 | `src/embedding_service.rs:30-255` |
| 本地嵌入服务 | `scripts/fingerprint/serve_embeddings.py:1-330` |
| KB 构建 | `scripts/knowledge/build_kb.py:97-230`、`571-700`；`kb_common.py:1663-1672`、`1977-2010` |
| 索引构建 | `scripts/fingerprint/build_index.py:145-218` |
| 文档文本约定 | `scripts/fingerprint/common.py:291-360` |

### A.2 State 知识

| 主题 | 位置 |
| --- | --- |
| `SCHEMA` / 23 表 | `src/store.rs:19-397` |
| `SCHEMA_VERSION` | `src/store.rs:563-565` |
| 迁移 `migrate_to_v1` | `src/store.rs:584-704` |
| 项目修订回填 | `src/store.rs:707-737` |
| 知识 revision 回填 | `src/store.rs:748-842` |
| 知识条目回填 | `src/store.rs:844-902` |
| `StateChangeInput`/写入 | `src/store.rs:902-1001` |
| 证据解析/关系 | `src/store.rs:1043-1180` |
| 证据行/材料范围 | `src/store.rs:1216-1310` |
| 知识 head/actor | `src/store.rs:1325-1437` |
| 知识版本写入 | `src/store.rs:1439-1530` |
| 精确身份匹配 | `src/store.rs:1589-1625` |
| 创建知识 | `src/store.rs:1627-1726` |
| 新增/撤回/核验/替代/legacy | `src/store.rs:1738-2351` |
| 知识视图加载 | `src/store.rs:2353-2425` |
| 兼容投影 | `src/store.rs:2437-2475` |
| 项目修订写入 | `src/store.rs:2483-2560` |
| 阻塞/开放问题 | `src/store.rs:2593-2695`、`2908-2935` |
| 五问总览 | `src/store.rs:2952-3250` |
| Store 打开/迁移/只读 | `src/store.rs:3258-3320` |
| `with_tx`/事件保留 | `src/store.rs:3343-3430` |
| 历史/项目修订/知识历史 API | `src/store.rs:4110-4333` |
| `ProblemState` 组装 | `src/store.rs:4501-4570` |
| 来源聚合/独立性 | `src/store.rs:7391-7595` |

### A.3 引擎/工作流/HTTP

| 主题 | 位置 |
| --- | --- |
| 初始指纹 | `src/engine/actions.rs:622-802` |
| 目标更新/项目修订 | `src/engine/actions.rs:1780-1905` |
| 人工核验 | `src/engine/actions.rs:2609-2720` |
| 报告指纹 | `src/engine/rounds.rs:501-520`、`173-437` |
| 决策上下文知识 | `src/engine/rounds.rs:1427-1520`、`1630-1640` |
| 知识提交/兼容投影 | `src/engine/rounds.rs:2065-2167` |
| state_updates 校验 | `src/workflow/validate.rs:333-480` |
| 提示词不可信/知识语义 | `src/workflow/llm.rs:32`、`45-46`、`51`、`98`、`102`、`104` |
| HTTP 路由 | `src/http.rs:137-181` |
| 本机 Host/Origin 守卫 | `src/http.rs:252-315` |
| 历史/总览/项目修订 | `src/http.rs:786-830` |

### A.4 数据与测试

| 主题 | 位置 |
| --- | --- |
| 512 条 KB | `data/knowledge/ctf_kb.jsonl` |
| KB 统计 | `data/knowledge/kb_stats.json` |
| 来源锁 | `data/knowledge/sources_lock.json` |
| 向量索引 | `data/knowledge/embeddings.jsonl`、`embeddings.meta.json` |
| 数据集 meta | `data/knowledge/fp_dataset_meta.json` |
| 模型训练配置 | `models/fingerprint/qwen3-embedding-0.6b-ctf/training_config.json` |
| 模型合并记录 | `models/fingerprint/qwen3-embedding-0.6b-ctf/merge_meta.json` |
| 评测报告 | `scripts/fingerprint/results/eval_report.md`、`eval_metrics.json` |
| KB 读取端测试 | `src/fingerprint/tests.rs:529-720` |
| 索引错误测试 | `src/fingerprint/tests.rs:2570-2709` |
| State V2 端到端 | `tests/state_v2.rs` |
| 知识传递 | `tests/state_passing.rs` |
| 迁移/知识 store 测试 | `src/store.rs:7920-8980` |
| 跨题/快照 | `tests/m2_recovery.rs:760-900` |
| 隐私脱敏 | `src/privacy.rs:122-145` |

---

## 附录 B：本次未执行/未读取

- 未运行 `cargo fmt`、`cargo clippy`、`cargo test`、`cargo run -- --demo`。
- 未运行任何赛题、执行器任务、网络搜索、远程探测或模型推理。
- 未启动 `serve_embeddings.py`，未加载 0.6B 权重，未验证 GPU/CPU 推理。
- 未读取 `baton-data/baton.db` 的业务行；只依据源码 DDL 与测试判断结构。
- 未读取 `~/.cache/baton/knowledge-sources/`（本机不存在）。
- 未修改任何业务代码、数据库、配置、模型或数据文件；只新增本报告。

---

**审计结论一句话**：Baton 已经具备“State 侧知识版本化 + 外部 KB 文件型检索”的基础，但外部 KB 仍然没有版本、审核、撤回和引用契约；当前最大的设计前置问题不是“知识不够多”，而是**外部知识与工程事实之间的可追溯边界还没有在数据结构中闭合**。
