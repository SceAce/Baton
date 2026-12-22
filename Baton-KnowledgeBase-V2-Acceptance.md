# Baton Knowledge Base V2 验收记录

**验收日期**：2026-12-22  
**代码分支**：`feat/state-v2`（在 `6e1e663` 之后继续实现发布事务、历史引用状态、legacy 映射、T10 审计与固定版本身份）  
**依据**：`Baton-KnowledgeBase-V2-Design.md`  
**结论**：Phase A1/A2/A3 与 T01–T12 均有实现和可执行测试；真实生产历史数据的盘点与迁移演练尚未执行，仅该项依赖真实数据（BLOCKED）。多用户身份按决定延期，不属于本期通过条件。

## 0. 验证命令与总计

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| 格式 | `cargo fmt --all -- --check` | PASS |
| 静态检查 | `cargo clippy --all-targets -- -D warnings` | PASS（0 warning） |
| Rust 测试 | `cargo test --no-fail-fast -- --test-threads=1` | **PASS：630 passed，0 failed（463 lib + 167 集成）** |
| 离线发布工具测试 | `python3 -m unittest scripts/knowledge/test_release_tool.py -v` | **PASS：8 passed** |
| 离线工具语法 | `python3 -m py_compile scripts/knowledge/build_release.py scripts/knowledge/release_tool.py` | PASS |
| WebUI 语法 | `node --check web/app.js` | PASS |
| M1 离线演示 | `cargo run -- --demo` | PASS M1 |
| 样例发布包 | `scripts/knowledge/build_release.py` + `release_tool.py` 临时目录运行 | 生成 catalog/manifest/CURRENT/APPROVED/policy，记录数核对通过 |

> 说明：`python3 -m unittest` 与 `cargo test` 是两个独立测试入口；发布切换中断、回滚与撤销测试在 Python 工具测试中执行，运行期加载/审批/策略过滤在 Rust 测试中执行。

## 1. 设计验收项 T01–T12

### T01 · P0-1：无证据/仅指纹/仅 KB 背景的未核验陈述不得进入已核验事实

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/store.rs::project_fact_state_conn` / `strict_fact_scope_ok_conn` / `verify_knowledge_tx`；`src/fingerprint/local.rs` 证据关系分类 |
| 测试名称 | `store::state_v2_tests::kb_reference_is_context_only_and_cannot_verify_or_become_fact`；`tests/state_passing.rs::structured_state_updates_persist_and_reach_next_context`；`tests/state_v2.rs::state_updates_boundary_and_five_questions_overview`；`store::state_v2_tests::human_verification_requires_evidence_and_blocks_model_override` |
| 测试输入 | (a) 仅 `kb_ref:<ref>` 证据的陈述申请人工核验；(b) 未核验的 `state_updates` fact / legacy facts；(c) 仅 `conclusion` / 非观察类引用申请核验；(d) 无证据未核验陈述 |
| 预期结果 | 三种输入都不能进入 `state.facts`；未核验内容仍保留在 `state.claims` 与规范化 `knowledge` 表；仅 KB 引用/判断对象不能通过人工核验 |
| 实际结果 | 全部测试通过：`record.state.facts` 为空，`claims` 含陈述；`verify_knowledge_tx` 返回 `verification_evidence_required`；`state.facts` 只在 verified+观察证据+当前范围时出现 |
| 是否通过 | **PASS** |
| 限制 | KB 引用目前只能通过 `kb_ref:<ref_id>` 字符串引用；结构化对象形式的引用输入未实现 |

### T02 · P0-2：材料范围不匹配 / 仅背景 / 纯转述报告不能作为核验依据

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/store.rs::verify_knowledge_tx`（`eligible_support`、范围校验、关系映射）；`src/fingerprint/release.rs::resolve_reference`（KB 仅 context/provenance） |
| 测试名称 | `tests/state_v2.rs::human_knowledge_verification_revisions_and_overview`；`store::state_v2_tests::human_verification_requires_evidence_and_blocks_model_override`；`store::state_v2_tests::kb_reference_is_context_only_and_cannot_verify_or_become_fact` |
| 测试输入 | 声明范围 `material:notes.txt` 的陈述用 `material:other.txt` 申请核验；只用 `source:only-label` 申请核验；只用 `kb_ref:kbr1` 申请核验；只用 `conclusion:con_v` 申请核验 |
| 预期结果 | 范围不匹配返回 409 `verification_scope_mismatch`；无有效观察/材料证据返回 409 `verification_evidence_required`；只有具备定位、范围和理由的证据可核验 |
| 实际结果 | 测试断言全部通过；`material:other.txt` 被拒绝；`source:`、`kb_ref`、`conclusion` 均返回 `verification_evidence_required`；合法同范围材料证据通过并进入 `state.facts` |
| 是否通过 | **PASS**（已覆盖 T02 规定的范围/背景/判断对象场景） |
| 限制 | 系统目前没有记录“报告是否仅转述 KB”的来源关系字段，无法自动判定“纯转述 KB 的报告”；此类报告若作为 `report` 观察引用仍可被人工引用。此限制已记录在验收报告与风险清单中，需要后续 evidence provenance 关系字段才能完全闭环 |

### T03 · P0-3：固定引用 v3 后发布 v4 并撤回 v3，不串版且权限独立

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/fingerprint/release.rs::resolve_reference` / `is_reference_revoked` / `archive_release_dir`；`src/fingerprint/local.rs`（按条目/版本过滤）；`scripts/knowledge/release_tool.py::activate` |
| 测试名称 | `tests/kb_v2_acceptance.rs::historical_reference_resolution_never_substitutes_current_version`；`fingerprint::tests::kb_release_loader_validates_hashes_and_applies_policy`；`scripts/knowledge/test_release_tool.py::test_rollback_preserves_policy_revocations_and_version_history` |
| 测试输入 | 发布 r3（kb-a = `version 3 content`），再发布 r10（kb-a = `version 10 content`）并设 CURRENT=r10；记录固定引用 `release=r3, revision=3`；随后策略撤销 `kb-a@3`，另一引用指向 `r10` |
| 预期结果 | v3 引用始终显示 v3 内容，绝不显示 v10；撤销 `kb-a@3` 后 v3 引用状态 `withdrawn`，v10 引用仍 `available`；无权限返回 `forbidden` 且无正文 |
| 实际结果 | 测试通过：`status=available` 内容为 `version 3 content`，不等于 v10；撤销后 `withdrawn` 且 v10 保持 `available`；`forbidden` 无 content/kb_id |
| 是否通过 | **PASS** |
| 限制 | 历史完整正文仅在归档 release 目录仍保留时显示 `available`；目录缺失时降级为 `excerpt_only` 或 `missing`，不把当前版本冒充旧版本。归档存储策略/清理策略尚未自动化 |

### T04 · P1-1：目标修改后旧事实立即退出投影

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/engine/actions.rs::update_target`（同事务调用 `rebuild_state_projection_tx`）；`src/store.rs::project_fact_state_conn`（项目修订与材料版本过滤） |
| 测试名称 | `tests/state_v2.rs::projection_invalidates_immediately_on_target_and_material_version_changes` |
| 测试输入 | 在目标修订 1 下写入并人工核验事实；门控下一轮模型；执行 `set_target` 后立即读取状态（不发生其他提交）；再上传同名材料新版本并读取状态 |
| 预期结果 | 目标修订变化后 `state.facts` 立即不含旧事实，旧知识仍保留在 `knowledge` 且 `project_revision=1`；材料版本变化后依赖旧版本的事实立即退出 facts |
| 实际结果 | 测试通过：`updated.state.facts` 不含旧事实，`claims` 为空；旧知识 `project_revision=1`；新版本材料上传后旧版本事实从 `facts` 移除 |
| 是否通过 | **PASS** |
| 限制 | 已验证历史条目标记待复核，但未实现单独的历史事实列表 UI |

### T05 · P1-8、9、16：同片段不能同时支持/反驳；争议材料不扩大范围

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/store.rs::verify_knowledge_tx`（复制新版证据后按来源删除冲突关系行；`effective_scope` 仅 verified 支持证据可更新，争议/证伪保留原 scope） |
| 测试名称 | `store::state_v2_tests::human_verification_requires_evidence_and_blocks_model_override`；`tests/state_v2.rs::human_knowledge_verification_revisions_and_overview` |
| 测试输入 | (a) 同一 `message:msg_v` 先 verified 再 disputed；(b) 已核验 `material:notes.txt` 陈述，用范围外 `material:other.txt` 提出 disputed |
| 预期结果 | 新修订中同一来源版本不能同时出现 supports/contradicts；争议不扩大 `material_scope`，仍为原声明材料 |
| 实际结果 | 测试通过：rev3 只有 1 条 `relation=contradicts`；争议后的 `material_scope.materials` 只含 `notes.txt` 的 material id，长度 1，不含 `other.txt` |
| 是否通过 | **PASS** |
| 限制 | 同一文档不同片段冲突的定位字段未实现；当前以 evidence ref 级别区分关系 |

### T06 · P1-2、3：模型别名/维度不变但替换正文或混入旧索引必须拒绝

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/fingerprint/release.rs`（manifest/CURRENT/APPROVED/kb_sha256/files 校验）；`src/fingerprint/local_model.rs::validate_index_meta`（相邻 `<stem>.meta.json` 校验 index_sha256/count/kb_sha256） |
| 测试名称 | `fingerprint::tests::kb_release_loader_validates_hashes_and_applies_policy`；`fingerprint::tests::local_model_rejects_index_meta_mismatch_before_network`；`tests/kb_v2_acceptance.rs::release_loader_requires_approved_local_reference_scope` |
| 测试输入 | (a) 篡改 release 的 `kb.jsonl` 字节但保留清单与模型名；(b) 索引 `.meta.json` 写入错误 `index_sha256`；(c) APPROVED scope 为 `pending_review`；(d) 未注册/CURRENT 哈希不一致 |
| 预期结果 | 加载在调用嵌入服务前失败（Error），不静默切换其他后端；状态为 `error` 且不报告正常条目数；旧/坏批次不会替换有效版本 |
| 实际结果 | 测试通过：错误信息包含“哈希不一致/索引文件哈希与元数据不一致/未批准”；mock 服务请求数为 0；离线工具坏批次失败后 CURRENT 仍指向旧 release |
| 是否通过 | **PASS** |
| 限制 | 只能校验索引哈希、模型名与元数据约定；无法仅凭服务回显模型名证明实际加载权重身份（设计已承认此边界） |

### T07 · P2-3：不同加载来源的状态诊断

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/fingerprint/release.rs`（`not_loaded` / `legacy_file` / `legacy_embedded` / `release` / `error`）；`src/fingerprint/mod.rs::kb_load_status`；`src/http.rs::knowledge_base_status` |
| 测试名称 | `fingerprint::tests::kb_load_status_reports_not_loaded_then_legacy_source`；`fingerprint::tests::kb_release_loader_validates_hashes_and_applies_policy`；`tests/state_v2.rs::local_http_guard_permissions_and_no_implicit_share_promotion`（`/api/knowledge-base/status`）；既有 `fingerprint::tests::default_kb_loads_and_missing_default_falls_back_to_embedded` |
| 测试输入 | 服务尚未加载；读取显式 legacy JSONL；读取批准发布包；篡改 KB；自定义路径缺失；默认路径缺失触发内嵌 fallback |
| 预期结果 | `not_loaded` 不报告已用条数；`legacy_file` 显示实际条数与 sha256；`release` 显示 catalog/release/policy/revoked；`error` 不伪装为 0 条命中；默认缺失走内嵌 fallback，自定义缺失报错不切内嵌 |
| 实际结果 | 测试通过：状态字段与条目数符合预期；`/api/knowledge-base/status` 返回 `not_loaded`/`legacy_file`；自定义缺失/篡改状态为 `error`；内嵌 fallback 由既有 fallback 测试覆盖 |
| 是否通过 | **PASS** |
| 限制 | 默认内嵌 fallback 的状态断言由既有 fallback 解析测试与解析分支共同覆盖，未单独构造 `legacy_embedded` 状态 HTTP 输入（原因是运行时默认路径解析依赖工作目录）；该分支在 `resolve_source` 中有明确状态赋值 |

### T08 · P1-4、5：旧摘录缺少历史批次时不得补造引用

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/store.rs::import_legacy_kb_excerpts`（确定性 ref_id、`legacy_unresolved=1`、`display_excerpt` 归档、幂等）；`src/fingerprint/release.rs::resolve_reference`（`legacy_unresolved` / `excerpt_only` / `missing`） |
| 测试名称 | `tests/kb_v2_acceptance.rs::legacy_fingerprint_candidates_map_to_idempotent_unresolved_excerpts`；`tests/kb_v2_acceptance.rs::historical_reference_resolution_never_substitutes_current_version` |
| 测试输入 | 旧 `fingerprints.candidates_json` 无 `kb_ref` 的候选（kb_id/title/excerpt）；仅有 `display_excerpt` 但归档 release 缺失/条目缺失；无摘录无归档；重复执行导入 |
| 预期结果 | 旧候选映射为 `legacy_unresolved` 记录，仅保留旧摘录；重复导入不增加记录；无历史批次/无摘录显示 `missing`，有摘录显示 `excerpt_only`；不映射到当前同名 ID/版本 |
| 实际结果 | 测试通过：首次导入 2 条、第二次 0 条；resolve 返回 `legacy_unresolved` 且含旧摘录；r3 缺条/缺 release 分别返回 `excerpt_only`/`missing` |
| 是否通过 | **PASS** |
| 限制 | 旧结论 `evidence_json` 中可能存在的历史 KB 线索尚未自动扫描；当前映射范围是旧指纹候选快照 |

### T09 · P1-6、7、14：私有/任意本地/跨工程/未授权远端/撤权后访问

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `src/fingerprint/mod.rs`（`kb_share_allowed` 外发检查）；`src/config.rs` / `config_api.rs`；`src/store.rs`（kb_ref 同题校验、kb_reference 关系白名单）；`src/fingerprint/release.rs`（policy revoked 过滤）；`src/http.rs`（本地 Host/Origin 守卫） |
| 测试名称 | `fingerprint::tests::embedding_kb_outbound_requires_explicit_permission`；`tests/state_v2.rs::local_http_guard_permissions_and_no_implicit_share_promotion`；`store::state_v2_tests::kb_reference_is_context_only_and_cannot_verify_or_become_fact`；`fingerprint::tests::kb_release_loader_validates_hashes_and_applies_policy`；`tests/kb_v2_acceptance.rs::historical_reference_resolution_never_substitutes_current_version` |
| 测试输入 | `kb_share_allowed=false` 的 embedding 模式；跨题 `kb_ref`；非法 `relation=supports`；策略撤销 `kb-a@3`；无权限 reader；非回环 Host/跨站 Origin；旧 JSONL 默认外发 |
| 预期结果 | 未授权外发零网络请求并返回 `Unconfigured`；跨题引用被拒绝；KB 关系只能 context/provenance；撤销/无权不泄露正文；本地文件权限 0700/0600 |
| 实际结果 | 全部测试通过：拒绝外发 `server.captured()==0`；跨题返回 `invalid_evidence_ref`；非法 relation 返回 `invalid_kb_relation`；撤权/无权返回 `withdrawn`/`forbidden`；权限与守卫测试通过 |
| 是否通过 | **PASS** |
| 限制 | 内部草稿/授权共享流程按本期范围未提供写入入口（因此不存在可泄漏路径）；多用户身份与逐审核者权限按决定延期（P2）。当前为可信本地单用户模型 |

### T10 · P2-7：返回 10 / 展示 3 / 明确引用 1 独立可审计

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `FingerprintCandidate.kb_ref`（release 固定身份写入 `candidates_json`）；`src/store.rs::kb_reference_audit`；`src/store.rs::record_kb_reference`（prepared/presented/cited/direct）；`knowledge_evidence kb_ref` |
| 测试名称 | `tests/kb_v2_acceptance.rs::t10_returned_presented_cited_are_independently_counted`；`tests/kb_v2_acceptance.rs::release_loader_requires_approved_local_reference_scope` |
| 测试输入 | 持久化指纹快照含 10 个带固定 `kb_ref` 的候选；记录 3 个 `presented`、1 个 `prepared` 引用；结论 `evidence_json` 明确引用 1 个 `kb_ref:presented-0` |
| 预期结果 | `returned=10`、`pinned_returned=10`、`presented=3`、`prepared=1`、`cited=1`；只准备未交付不计展示；统计声明 coverage 非全量推断 |
| 实际结果 | HTTP 审计接口返回上述精确值且测试通过；release 候选携带固定 `catalog_id/release_id/revision/content_sha256` |
| 是否通过 | **PASS** |
| 限制 | 只有持久化过的候选快照能证明“返回过”，未保存调用只能判未知；`coverage=provided_records_only`；前端展示记录尚未自动采集（调用方需显式记录 presented） |

### T11 · P2-4、8、10：重复导入/变更顺序/坏批次不破坏版本

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `scripts/knowledge/release_tool.py::plan_entries`（按 kb_id + content_sha256 复用修订，内容变化追加修订）；`build`（staging 校验后 rename，失败清理，CURRENT 不切换）；`scripts/knowledge/build_release.py` |
| 测试名称 | `scripts/knowledge/test_release_tool.py::test_reimport_same_content_reordered_reuses_revisions_and_bad_batch_keeps_current`；`test_atomic_build_and_status`；`test_validation_failure_keeps_current_release` |
| 测试输入 | 两次构建相同 2 条 KB（第二次调换行序）；随后用非法 JSON 行构建 r3 |
| 预期结果 | 同内容复用 revision 1，不新增修订；源 ID/来源字段保留；坏批次失败且 CURRENT 仍指向前一有效版本 |
| 实际结果 | 测试通过：`kb_revisions` 为 `(kb-a,1),(kb-b,1)`，来源 URL 保留；坏批次失败后 status 仍为 r2 |
| 是否通过 | **PASS** |
| 限制 | 当前离线工具以本地管理工具身份操作，不提供多人审批工作流；内容变化时的修订历史可追溯，但 `kb_actions` 目前为本地操作审计 |

### T12 · 发布与恢复：写入/切换/日志中断与回退

| 项目 | 内容 |
| --- | --- |
| 实现位置 | `scripts/knowledge/release_tool.py`（staging 写入 → 校验 → 原子 rename → catalog 事务 → CURRENT 原子替换；`activate`；`recover` 补记 `activate_recovered`；策略独立）；`src/fingerprint/release.rs`（`APPROVED.json` 审批门、CURRENT/manifest/kb/files 校验、policy current 过滤） |
| 测试名称 | `scripts/knowledge/test_release_tool.py` 全部 8 项（含 `test_half_written_unreferenced_release_is_ignored`、`test_validation_failure_keeps_current_release`、`test_recover_backfills_missing_activation_audit`、`test_recover_rejects_unregistered_pointer`、`test_rollback_preserves_policy_revocations_and_version_history`、`test_missing_current_reports_unavailable`）；`tests/kb_v2_acceptance.rs::release_loader_requires_approved_local_reference_scope`；`fingerprint::tests::kb_release_loader_validates_hashes_and_applies_policy` |
| 测试输入 | 半写入且未被 CURRENT 引用的发布目录；坏批次构建；删除 activate action 后执行 recover；CURRENT 指向未注册 release；策略撤销 kb-b 后回退到旧 release；首次无 CURRENT；运行期加载未批准/篡改/撤权包 |
| 预期结果 | 只看到完整旧包或完整新包；失败不改变 CURRENT；中断后 recover 补记审计；未注册指针拒绝；回退不恢复已撤销权限；无有效包明确 unavailable/error；未批准包运行时拒绝 |
| 实际结果 | Python 8 项测试与 Rust 加载器测试全部通过；`recover` 补记 `activate_recovered` 且二次运行幂等；回退后 `policy_version=p2`、`revoked_ids=["kb-b"]` 保留；运行时 `APPROVED.json` 缺失/scope 不满足返回 Error |
| 是否通过 | **PASS** |
| 限制 | 故障为可控模拟（临时目录/手工构造半成品/删除 action），未在真实生产目录与多进程并发切换环境演练；真实生产切换前仍需按设计 §7 备份并演练 |

## 2. 其他验收补充

| 项目 | 实现位置 | 测试 | 结果 |
| --- | --- | --- | --- |
| 历史引用六种状态 | `release.rs::resolve_reference` | `tests/kb_v2_acceptance.rs::historical_reference_resolution_never_substitutes_current_version` | PASS：available / excerpt_only / legacy_unresolved / missing / withdrawn / forbidden |
| 旧客户端 facts 语义提示 | `web/app.js::buildCognitionFragment` | `node --check web/app.js`（文本提示，无浏览器自动化） | PASS（语法）；WebUI 人工视觉未测 |
| 旧历史 `legacy_unresolved` 机制 | `store.rs::import_legacy_kb_excerpts` + HTTP import-legacy | `tests/kb_v2_acceptance.rs::legacy_fingerprint_candidates_map_to_idempotent_unresolved_excerpts` | PASS；真实历史数据盘点/实际迁移结果 **BLOCKED**（依赖真实数据） |
| 固定候选身份 | `FingerprintCandidate.kb_ref`；`local.rs` 解析并验证 `kb_meta` | `fingerprint::tests::kb_release_loader...`；`tests/kb_v2_acceptance.rs` T10/T06 | PASS |
| 发布审批门 | `release.rs::validate_approval`；`APPROVED.json` | `tests/kb_v2_acceptance.rs::release_loader_requires_approved_local_reference_scope` | PASS |

## 3. 明确延期与外部依赖

| 项目 | 状态 | 原因 |
| --- | --- | --- |
| 真实生产旧历史数据只读盘点、可恢复比例统计、实际迁移结果 | **BLOCKED** | 需要用户的实际历史 `baton.db`、旧 KB/索引文件与授权数据；当前只完成迁移机制和合成数据测试 |
| 多用户账号/会话/RBAC/多人审核工作流 | **NOT TESTED / 明确延期** | 产品定位为单机单用户；按用户审查意见延期，不引入用户系统 |
| 完整历史全文本地归档管理界面 | **NOT TESTED / 延期** | 当前提供 excerpt/archived release 解析与状态接口；管理端编辑/导出 UI 不在本期 |
| 纯转述 KB 报告的循环采信检测 | **NOT TESTED / 延期** | 需要报告记录 KB 派生来源关系字段；当前以来源类别和人工核验边界兜底 |
| 旧客户端升级提示页完整 UI 说明 | **PASS（基础提示）/ 未做浏览器验证** | 已加 WebUI 提示文本；未做 Playwright 视觉回归 |


## 4. 自审补记（2026-12-22）

- KB 引用写入做输入边界校验（长度、同题归属、摘录截断到 4000 字符并自动计算摘要）。
- 历史摘录解析核对 `display_excerpt_sha256`，摘要不匹配时不再展示摘录。
- `kb_reference_audit.cited` 改为有效 ref_id 并集统计（knowledge_evidence ∪ 结论引用 ∩ 本题目 kb_references）。
- 发布工具每次激活/回退均追加 `activate` 审计记录。
- 重新验证：`cargo test --no-fail-fast -- --test-threads=1` 630 passed；Python release tool 8 passed；fmt/clippy/demo/node check 通过。
