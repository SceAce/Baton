# Baton V1 验收记录

- **验收日期**：2026-12-19（Asia/Shanghai）
- **版本**：Baton v0.1.0（API version `v1`）
- **运行环境**：Linux x86_64，Rust 1.100（edition 2021），SQLite bundled；浏览器验证使用 Playwright 1.66.1 + Chromium（headless）
- **代码范围**：`src/`（七个模块、引擎、HTTP/SSE、存储、快照、演示）；`web/`（HTML/CSS/JS WebUI）；`tests/`（M2 与 EC-01..EC-18 集成验收）；`data/knowledge.jsonl`；`examples/search_smoke.rs`
- **结论口径**：分列「工程测试」「人工确认的题目结果」「真实服务联调」。模拟通过、真实通过、失败、未运行分别记录；未实际运行的能力保留「未运行」。

## 1　工程检查（全部已运行并通过）

| 检查 | 结果 | 说明 |
|---|---|---|
| `cargo fmt --all -- --check` | 通过 | 全仓（含 tests、examples）格式一致 |
| `cargo clippy --all-targets -- -D warnings` | 通过 | 0 warning；`-D warnings` 下无错误 |
| `cargo test` | **通过：342 passed，0 failed** | lib 单测 284 + 集成验收 58（M2 11 项、EC-01..EC-18 47 项） |
| `cargo run -- --demo` | **通过：PASS M1** | 启动真实 Axum 服务、Mock 规划器、执行器与快照；不访问公网 |
| `cargo run -- --acceptance` | 通过（运行 M1 并提示自动化套件入口） | M2/EC 结果以 `cargo test` 为准 |

M1 离线演示末尾输出：

```text
[2/6] 并发任务完成：行数 3；alpha 2 次；beta 1 次；任务数 2；快照 2 份
[3/6] 追问回答：“不同内容的数量是 2。”；任务数仍为 2，未新增任务/尝试
[4/6] 暂停后重复回放同一候选事件：候选 1 条、来源 1 个、candidate_detected=1；暂停期间模型调用数不变
[5/6] WebUI 首页与完整状态可读取；持久化记录已保留
[6/6] 刷新后仍为暂停状态；2 个任务、1 条待确认候选、原始材料与快照保留
PASS M1：3 行 / alpha 2 / beta 1 / 不同内容 2 / 任务数 2 / 重复候选只提醒一次
```

> M1 使用原始文档约定的 UTF-8 文本 `alpha\nbeta\nalpha\n`（保留末尾换行）。演示验证的是工程链路与可恢复记录，**不代表实际比赛解题率**，也**没有自动提交 Flag**。

## 2　M2 异常恢复测试

测试文件：`tests/m2_concurrency.rs`、`tests/m2_idempotency.rs`、`tests/m2_recovery.rs`（共 7 个用例，全部通过）。

| 用例 | 实际结果 | 证据 |
|---|---|---|
| M2-1 六任务并发、隔离与报告 | 默认 5 个 Worker 并发；6 个任务受 Gate 门控；原件只读、各 attempt 独立副本互不影响；6 份报告各自保留；并发峰值受控 | `m2_1_six_controlled_tasks_concurrency_isolation_and_reports` |
| M2-2 重复提交/重复 finalize | 同一 `request_id` 同内容只创建一道题；同 `request_id` 不同内容返回 409；重复 finalize 只计一次 | `m2_2_duplicate_finalize_is_idempotent`、`m2_2_duplicate_create_is_idempotent_and_conflicting_request_id_is_409` |
| M2-3 重启恢复 | 重启把运行中 attempt 标为 `interrupted`、生成中断报告，并启动排队任务；保留旧报告与快照 | `m2_3_restart_marks_running_interrupted_and_starts_queued_task` |
| M2-4 旧运行迟到 | 新运行先提交；迟到的旧报告 `late=true`、不进入决策轮次、不替换最新结论/事实/最新报告 | `m2_4_late_old_run_does_not_overwrite_new_run` |
| M2-5 跨题快照 | 用题 A 路径访问题 B 快照被拒绝（404） | `m2_5_cross_problem_snapshot_is_rejected` |
| M2 快照恢复 | 暂停状态下从快照恢复文件；沿用 `task_id`、生成新 `attempt_id` 与 `restored_from_snapshot_id`，旧快照保留 | `m2_snapshot_restore_restores_workspace_files_while_paused` |

## 3　第一批 EC-01..EC-08 验收

### EC-01　停止时决策模型未返回
- **模式**：ScriptedPlanner + Gate + 真实 HTTP/引擎/执行器（离线）。
- **操作/实际**：
  - 模型 gated 未返回时停止：服务端确认 `stopping/stopped`，队列 attempt 取消并产生取消报告；放行旧答复后不再派发新任务/user 不回到 running；重启仍为停止态。
  - 运行中 shell 任务停止：取消排队并实际终止运行中子进程组；停止后计数/状态不新增。
  - 对照暂停：在途报告可交回并保留，排队任务不启动；继续后恢复等待/调度。
- **结论**：通过。**证据**：`tests/ec01_control.rs`：`ec01_stop_while_planner_pending_discards_old_reply`、`ec01_stop_cancels_queued_and_terminates_running`、`ec01_pause_keeps_inflight_report_and_holds_queue`。

### EC-02　五个 Worker 同时上报同一缺件
- **模式**：ScriptedPlanner + 真实 HTTP/引擎；5 个缺件任务并发。
- **操作/实际**：5 份 waiting_material 报告与 5 份快照均保留并合并为一个缺件组（列出全部 5 个任务/报告）；等待期间 `workflow_calls` 保持 1，不额外调用模型；只补交一次附件后，仅 5 个受影响任务各新增 1 次 attempt 并完成，未新增任务；不同题目同名缺件不合并；不同 pinned sha256 版本分组隔离。
- **结论**：通过。**证据**：`tests/ec02_missing.rs`：`ec02_five_tasks_missing_same_material_merge_and_requeue`、`ec02_same_missing_name_in_different_problems_is_not_merged`、`ec02_pinned_different_versions_are_separate_groups`。

### EC-03　决策中更正目标 + 报告同时到达
- **模式**：ScriptedPlanner（gated）。
- **操作/实际**：轮次读取旧目标后 gated；用户更正目标，再到达新报告，放行旧答复；旧答复按 `target_revision` 判 stale 不提交；新目标与两份报告在下一轮可见且报告只处理一次；普通候选新增不会取消/重跑在途决策。
- **结论**：通过。**证据**：`tests/ec03_target.rs`：`ec03_target_update_during_round_discards_stale_reply`、`ec03_candidate_added_during_round_does_not_cancel_or_rerun`。

### EC-04　重复提交、重复上报与旧运行迟到
- **模式**：ScriptedPlanner + 真实 HTTP/存储。
- **操作/实际**：重复 create（同 `request_id` 同内容）复用同一题；同 `request_id` 不同内容 409 `request_id_conflict`；重复 followup/控制/任务重试带 `request_id` 重放幂等、旧 `expected_control_version` 报 409；重复候选决定幂等；两个不同任务产生相同文本/候选值仍保留各自任务与来源（同候选按值+材料版本合并来源且保留全部来源）；恢复后新运行完成再交回旧运行：旧运行/报告保留可追溯、迟到标记生效、当前事实与最新报告仍引用新运行。
- **结论**：通过。**证据**：`tests/ec04_idempotency.rs` 的 6 个用例（`ec04_duplicate_create_replays_same_problem_and_conflicting_content_is_409`、`ec04_duplicate_followup_message_is_stored_and_processed_once`、`ec04_control_replay_is_noop_and_stale_expected_version_is_rejected`、`ec04_task_retry_is_idempotent_and_stale_expected_version_is_rejected`、`ec04_same_text_and_candidate_keep_both_sources_and_candidate_decisions_are_idempotent`、`ec04_late_old_run_does_not_override_restored_new_run`）。

### EC-05　快照写失败/提交前崩溃/提交后崩溃
- **模式**：Faults（注入快照写失败、在轮次提交后暂停）+ `crash()`/同目录重启。
- **操作/实际**：
  - 注入下一次快照写入失败：报告显式 `failed`/错误信息，不发布半份可恢复快照；后续仍可继续。
  - 提交前崩溃：重启后恢复轮次把待处理报告重新处理一次，仅一个 committed 环境污染前轮；`interrupted` 记录可查。
  - 提交后、页面答复前崩溃：重启找回已提交任务，不重复创建任务或重复已提交轮次。
  - 启动恢复：运行中 attempt 标 `interrupted`，从有效快照 restore 保留快照/报告并沿用 `task_id` 生成新 attempt；跨题恢复被拒绝。
- **结论**：通过。**证据**：`tests/ec05_crash_recovery.rs` 的 4 个用例；另见 M2-3/M2-5 与快照恢复用例。

### EC-06　候选误报、重复通知与断线
- **模式**：Observer 显式 `CandidateEvent` 重放 + 真实报告/日志扫描 + 真实 HTTP；浏览器侧用 Playwright 验证（见 §6）。
- **操作/实际**：
  - 同 `event_id` 重放不新增候选/事件；不同事件同候选值+同材料版本合并来源并保留全部任务/报告/日志/摘录；排除后重复事件/重扫静默保留、不提醒、不回到 pending、不自动 solved；断线期间产生的新候选在重开/补取时提醒一次。
  - 示例/占位文本候选也进入 pending；人工 `confirm` 只改变候选状态，题目仍 `waiting_user`/`outcome=None`；两任务报告同候选合并为一条并保留双方来源；旧/新材料的同值候选分开并标 `stale_material`。
  - 浏览器验证：自然路径产生候选时提醒一次；刷新不重复提醒；离线后重连补回新候选通知、旧候选不重播；确认/排除 toast 仅一次。
- **结论**：通过。**证据**：`tests/ec06_candidates.rs` 5 个用例 + Playwright 截图 `docs/evidence/04-candidate-confirm-busy.png`、`docs/evidence/05-offline-reconnect.png`。

### EC-07　模型/外部服务无法使用
- **模式**：ScriptedPlanner 错误/延迟 + 本地 axum mock HTTP（搜索/对话/embedding）；不访问公网。
- **操作/实际**：正常空计划进入显式等待并保留旧结论；Real 缺少 `base_url` 或 `model` 时不静默回退 Mock（`mode=unconfigured`，无任务）；主模型超时/非法 JSON/缺任一必要字段均整体拒绝、不提交坏状态、不派发任务，保留上次有效事实/结论/待处理报告，随后可重试成功；辅助服务（搜索空结果、超时、坏 JSON、对话/指纹未配置）在报告中分别明确说明，不阻塞其他任务完成与状态查看。
- **结论**：通过。**证据**：`tests/ec07_failures.rs` 6 个用例、`src/workflow/` 82 个单元测试（含本地 mock 超时/HTTP 错误/缺字段）。

### EC-08　材料越界、外部内容混入指令、密钥
- **模式**：真实 HTTP/引擎/执行器 + 本地捕获型 mock 服务（workflow/search/dialogue/embedding）；ReAct/提示注入文本为模拟内容。
- **操作/实际**：
  - 跨题快照读取/恢复拒绝（另由 M2-5 覆盖）。
  - 未授权附件（`allow_external=false`）：所有出站请求仅含元数据，不出现附件正文、私有标记、占位密钥、候选值，也不出现配置的服务 API key（Authorization 头仅带对应服务 key）。
  - `allow_external=true`：正文允许按策略发送，但私有标记、密钥、候选仍被替换为脱敏占位符。
  - 敏感串仅出现在附件文件名时，workflow 上下文、probe 元数据与 embedding 请求同样脱敏。
  - 模拟指令只作为不可信资料，计划中任务集合等于 mock 返回计划，无额外 shell/任务、无自动确认/自动 solved。
  - 服务失败响应体含密钥与敏感原文时，不向客户端状态/事件/报告回显 key。
- **结论**：通过。**证据**：`tests/ec08_security.rs` 4 个用例（`ec08_outbound_redaction_blocks_unauthorized_material_and_injection`、`ec08_service_failure_bodies_do_not_leak_keys_or_sensitive_content`、`ec08_unconfigured_services_do_not_leak_configured_keys`、`ec08_sensitive_attachment_filename_is_redacted_before_sharing`）。

## 4　第二批 EC-09..EC-18 验收

| 编号 | 场景 | 实际结果 | 结论 | 证据（测试文件 / 用例） |
|---|---|---|---|---|
| EC-09 | 只有文字目标、无附件 | 创建成功（201）；需要附件的任务进入等待并给出缺件原因，不阻塞展示已有 facts/conclusion；补交一次后只重排受影响任务，无关任务不重跑、旧报告不变 | 通过 | `tests/ec09_12_materials.rs::ec09_text_only_target_waits_for_attachment_and_requeues_only_affected_tasks` |
| EC-10 | 空文件、未知格式、超限上传 | 分别返回 400 `empty_file`、415 `unknown_format`、413 `payload_too_large`（无文件 400 `no_files`）；失败上传不产生材料/任务/报告/快照/事件/控制版本变化；扩展名与魔数冲突策略按实现固定并验证 | 通过 | `tests/ec09_12_materials.rs::ec10_empty_unknown_and_oversized_uploads_are_rejected_without_side_effects`、`ec10_extension_magic_conflict_policy_matches_implementation` |
| EC-11 | 同名附件重传新内容 | 生成 v2（新 material_id/sha256），原件/v1 blob/旧工作区/旧快照/旧指纹与旧报告保留；v2 初始与任务指纹绑定 v2；固定 requirements v1 的任务仍使用 v1；未固定任务与指纹目标使用 v2 | 通过 | `tests/ec09_12_materials.rs::ec11_same_name_reupload_creates_v2_keeps_old_version_and_old_reports` |
| EC-12 | 5 个任务运行时第 6 个到达 | 默认 5 Worker：5 running + 1 queued，峰值 ≤5，释放一个名额后第 6 个仅启动一次；分别验证完成、失败 shell、缺件等待三种释放路径，均不重复启动 | 通过 | `tests/ec09_12_materials.rs::ec12_six_gated_tasks_default_five_workers_one_queued_then_release`、`ec12_failed_shell_releases_exactly_one_slot_and_sixth_starts_once`、`ec12_missing_material_wait_releases_slots_without_duplicate_starts` |
| EC-13 | 两份有效报告结论相反 | 报告 A `answer=left` 与报告 B `answer=right` 并列保留；`conflicts` 仅 1 条 `pending`，双方 side 均带 report/task/attempt/适用材料版本/依据；旧结论/facts 不被覆盖；同值报告不误报冲突 | 通过 | `tests/ec13_15_consistency.rs::ec13_contradictory_reports_are_kept_pending_side_by_side`、`ec13_same_text_analysis_claim_does_not_conflict`；截图 `docs/evidence/03-conflicts-sources.png` |
| EC-14 | 指纹、搜索和对话引用同一资料 | 真实模块 + 本地 mock：三模块引用同一 KB URL，`sources` 聚合出 1 条目标来源，`shared=true`，`kinds=[dialogue,fingerprint,search]`，独立证据数=3；重复搜索/同模块重复转述不增加独立计数；facts 只来自 planner，搜索/对话文本不自动升级为事实 | 通过 | `tests/ec13_15_consistency.rs::ec14_fingerprint_search_and_dialogue_share_one_source`；截图 `docs/evidence/03-conflicts-sources.png`（同结构展示） |
| EC-15 | 同一任务反复提出且无新依据 | 重复同 spec 不新建任务/attempt，`task_suppressed` 事件、`suppressed_count` 增加，保留旧报告；随后明确重试保留旧 attempt/报告并新增 attempt_no=2 新运行 | 通过 | `tests/ec13_15_consistency.rs::ec15_duplicate_task_is_suppressed_and_explicit_retry_keeps_old_attempt` |
| EC-16 | 网页断线期间事件记录已过期 | `BATON_EVENT_RETENTION=5` 场景：旧游标请求 events 返回 410 `history_expired`（含 `min_seq`/`last_seq`）；SSE 以旧 `after` 或 `Last-Event-ID` 收到唯一 `event: reset`（reason=`history_expired`）后结束；重新 GET state 后用新游标重订阅可收到后续事件；刷新/重读不创建任务、不增加 planner 调用 | 通过 | `tests/ec16_18_lifecycle.rs::ec16_history_expired_returns_410_and_sse_reset_then_resubscribe`、`ec16_sse_and_events_replay_catchup_and_refresh_do_not_create_tasks`；浏览器离线/重连补取见 §6 |
| EC-17 | 两个标签页同时继续，或停止后旧页面继续 | 同一 `control_version` 并发两次 resume：恰好 1 次 200、1 次 409 `stale_control_version`，只提交一轮；停止后旧版本 resume/retry/task retry 全部 409、题目保持 stopped、无新事件、无新 planner 调用；刷新后最新版本 resume/retry 也按状态拒绝 | 通过 | `tests/ec16_18_lifecycle.rs::ec17_two_concurrent_resumes_same_version_exactly_one_wins`、`ec17_old_page_after_stop_is_rejected_and_stays_stopped` |
| EC-18 | 时间或费用已到上限且仍有任务排队 | 费用与时间上限均触发 `waiting_user`、`budget_limit_reached` 错误码与 `cost_limit_reached`/`time_limit_reached` 明确标记；达到上限的同一轮新建任务与既有排队任务均不启动，不再新增模型调用；已返回报告保留未处理；未调整 resume/retry 409；一次调整额度后恢复、任务各运行一次、保留报告被处理、不二次触发等待 | 通过 | `tests/ec16_18_lifecycle.rs::ec18_cost_limit_blocks_new_calls_and_queue_then_adjust_resumes`、`ec18_time_limit_blocks_new_calls_retains_report_and_adjust_resumes`、`ec18_configured_mock_cost_per_call_is_charged_and_adjust_resumes` |

补充覆盖（不单独占 EC 编号）：
- SSE 回放/补取：`tests/ec16_18_lifecycle.rs::ec16_sse_and_events_replay_catchup_and_refresh_do_not_create_tasks` 校验 REST 与 SSE 事件 seq 一一对应、`after`/`Last-Event-ID` 中段续传无漏、刷新/重订阅不产生任务。
- UI 候选/离线/安全渲染：Playwright 脚本 34/34 通过（自然路径候选提醒、确认/排除幂等、离线指示、重连补取事件与候选、恶意 HTML/JS 纯文本、结束本题依据校验、刷新持久化）。

## 5　V1 真实服务联调记录

| 服务 | 模式 | 实际接入 | 结果 | 说明与证据 |
|---|---|---|---|---|
| 公开搜索（Search） | 真实 | `searxng` 适配器 → `https://searxng.world` | **真实通过** | 2026-12-19 两次运行：`status=ok`、`provider=searxng`、`results=5`、耗时约 1.34–1.38 s。命令见下。仅验证连通/解析，未评估结果质量或限流。 |
| Workflow 主模型 | 真实 | 未配置 | **未运行** | 环境无 `BATON_WORKFLOW_BASE_URL`/`MODEL`/`API_KEY`、无本地 Ollama/模型服务。OpenAI 兼容适配器已实现，并通过 workflow 单元测试及 EC-07/EC-08 的本地 mock 联调；**未对真实模型服务执行调用**。 |
| Fingerprint 已有指纹模型 | embedding / 0.xB 小模型 | 未配置 | **未运行** | 无 embedding 端点与训练小模型。实现了 embedding 适配器与本地 `local` 关键词知识库；真实本地运行的是 `local` 确定性匹配器，**不是 0.xB 神经模型**；embedding 适配器通过本地 mock 测试。 |
| Dialogue 对话服务 | 真实 | 未配置 | **未运行** | 无 `BATON_DIALOGUE_*` 端点/模型/key。两阶段调用（small → reasoning）与失败保留逻辑已实现，并通过本地 mock/单元测试；未连接真实模型。 |
| 本机执行器/shell | 真实 | 本机 POSIX shell | **真实通过** | 文本统计、独立工作区副本、超时/取消/输出上限、快照写入与恢复均通过测试；**不是操作系统级沙箱**。 |
| WebUI | 真实浏览器 + 本地真实服务 | Chromium + `--mock` 服务 | **真实通过（本地）** | 主流程与候选/离线/重连/安全渲染；无外部 CDN。未在 Firefox/Safari/真机测试。 |

公开搜索复核命令：

```sh
BATON_SEARCH_PROVIDER=searxng BATON_SEARCH_BASE_URL=https://searxng.world \
  cargo run --example search_smoke -- "CTF writeup"
```

本次输出摘要：

```json
{"status":"ok","provider":"searxng","duration_ms":1379,"results":5,"error":null}
```

## 6　WebUI 浏览器验证

使用 Playwright + Chromium 对 `cargo run -- --mock` 启动的真实本地服务进行端到端操作，脚本与截图保存在 `/tmp/baton-ui-test/review/`（临时证据，不随仓库提交），代表性截图已归档到 `docs/evidence/`：

- `01-create-modal.png`：新建题目弹窗（多附件/私有标记/允许外发/预算）。
- `02-completed-dashboard.png`：文本任务完成后的状态、结论、事实、证据、任务与快照。
- `03-conflicts-sources.png`：冲突结论（双方依据/材料版本/待确认）与共同出处展示（以本地构造数据验证渲染）。
- `04-candidate-confirm-busy.png`：候选确认按钮请求期间禁用并标记 `aria-busy`。
- `05-offline-reconnect.png`：离线重连后补回新候选与事件流。

通过的自动化断言（均无页面异常与原生 dialog）：

- **首屏/新建/任务收敛（48/48）**：空状态、健康与能力显示、必填/预算校验、焦点管理、多文件上传、私有标记/外发选项、创建后自动选中、任务完成收敛、追问回答 `不同内容的数量是 2。`、刷新恢复不重复派发、快照/控制/目标/材料/结束等界面流程。
- **候选/离线/重连/安全渲染（34/34）**：自然路径候选检测与提醒仅一次、确认按钮 loading/禁用、确认/排除幂等与持久化、离线 SSE 指示、重新上线后事件与候选补取、旧候选不重复提醒、旧材料候选标记、恶意 HTML/JS/附件名按纯文本展示、已确认解决需保留依据（取消勾选且空依据被拦截）、结束后追问与按钮锁定、刷新后状态保持。

说明：双标签页“旧页面 409 后自动刷新并继续”的最终等待在 Playwright 脚本中使用了不推送事件的 `StubEventSource`，其末尾等待超时属测试脚手架限制；stale 409 提示与刷新断言已通过，双标签并发/旧页面控制语义由 `tests/ec16_18_lifecycle.rs` 的 Rust 测试完整覆盖。

## 7　验收期间修复的引擎/界面缺陷（均有回归测试）

1. **停止/结束时排队 attempt 500**：`cancel_queued_and_signal_tx` 将 INTEGER `attempt_no` 按 String 读取，导致存在排队任务时 stop/finish 返回 500；已修复类型映射（EC-01）。
2. **等待缺件期间额外模型调用**：waiting_material 报告可在 coordinator 抑制与轮次启动之间到达，触发空规划轮次；现在 coordinator 循环抑制且 `run_round` 入口二次守卫，并同步修订版本（EC-02）。
3. **补交材料后多出空轮次**：`run_round` 捕获的 `input_revision` 可能落后于快照；现在在插入事务中读取当前 revision，避免 decided/input 漂移（EC-02）。
4. **冲突检测漏报**：原结论解析不支持 shell `stdout:` 多行及 `（stdout 共 N 字节）` 后缀；已按行解析并清理后缀，支持两个 shell 任务相反 `key=value` 报告形成 `pending` 冲突（EC-13）。
5. **崩溃模拟后幽灵轮次**：`shutdown()` abort coordinator 后未等待其退出，可能再派生 worker 提交旧计划；现在先停止并等待 coordinator/observer，再循环排空 worker，并在 `start_round`/`run_round`/`spawn_attempt` 检查取消信号（EC-05）。
6. **预算触顶同轮新建任务仍被启动**：claim 与预算检查存在 TOCTOU；现在 claim 事务内判断费用/时间上限，coordinator 与 `run_round` 入口重新读取当前记录并复查上限（EC-18）。
7. **出站脱敏泄漏**：
   - `recent_conclusions[].request_text` 未脱敏（题目私有标记泄漏到下一轮 workflow 请求）；已修复。
   - probe 元数据中的任意字符串（归档条目名、PDF header、notes 等）、附件文件名、任务 requirements 名称未统一脱敏；现递归按题目策略处理。
   - 密钥正则的 `\b` 边界导致 `_sk-...` 这类嵌在文件名中的密钥漏脱敏；已调整匹配（EC-08）。
8. **候选提醒在初始加载时丢失**：若候选在页面首次加载 state 前已产生，旧逻辑把所有已存在候选加入已提醒集合，用户收不到提醒；现在使用 `localStorage` 按题目持久化已提醒候选 ID，首次出现提醒一次，刷新/重连不重复（EC-06）。
9. **浏览器断线时 SSE 指示不更新**：Chromium 离线时既有 EventSource 可能短暂保持；现在 `offline` 事件主动关闭连接并置重连状态，`online` 后从最后游标重连补取（EC-06/EC-16）。
10. **任务最新报告语义**：`latest_report` 统一为“最近一条非 late 报告”，迟到旧结果不覆盖当前结果；新 attempt 运行期间仍可查看上一份有效报告（EC-04/M2-4）。

## 8　未运行项与限制

- **真实 Workflow/Dialogue/Embedding 模型联调未运行**（无凭据/端点/本地模型），详见 §5；不得将本地 mock 或 `local` 关键词匹配器表述为真实模型通过。
- **原始规划文档缺失**：仓库仅含 [Baton-v1-Implementation.md](../doc/TaskPlanDocument/Baton-v1-Implementation.md)（EC 边界与验收补充），未包含其引用的原始 Implementation/Plan 主文档；任务编号与实现范围按补充文档及 [AGENTS.md](../AGENTS.md) 推导。
- **浏览器兼容性**：仅 Chromium（Playwright 1.66.1）；未运行 Firefox/Safari 与真实移动设备（仅做 390×844 视口截图检查）。
- **事件保留**默认不裁剪；EC-16 的 410/reset 仅在配置 `BATON_EVENT_RETENTION` 时出现。
- **shell 安全边界**：执行器使用独立副本、输出上限、超时与进程组终止，但不是 OS 级沙箱；不要直接执行不可信模型生成的 shell 任务。
- **真实 LLM 防提示注入**为提示词与上下文脱敏的纵深防御，不是形式化保证。
- **公共搜索**仅验证 SearXNG 适配器一次真实连通/解析；未验证 Tavily/Brave/DDG 真实账号与限流。
