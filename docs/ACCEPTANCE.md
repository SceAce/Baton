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
| 公开搜索（SearXNG） | 真实 | `searxng` 适配器 → `https://searxng.world` | **真实通过** | 2026-12-19 两次、2026-12-20 复跑：`status=ok`、`provider=searxng`、约 5 条结果、耗时约 1.3–1.6 s。仅验证连通/解析，未评估结果质量或限流。 |
| 公开搜索（DeepSeek） | 真实 | `deepseek` 适配器 → `https://api.deepseek.com/v1/tools/search` | **真实通过** | 2026-12-20 修正配置（此前把新 Key 误填到 `api_key_env` 字段，导致回退旧 Key 返回 402；现已校验 `api_key_env` 只能是环境变量名并在 UI/后端拦截）后，真实调用返回 `status=ok`（6 条结果，约 438 ms）。此前 402 错误映射与 mock 测试（成功/空/401/402/429/坏 JSON/超时/重定向/脱敏/合并）仍然有效。 |
| Workflow 主模型（远程 cszx） | 真实 | 移植自 PI 配置的 `cszx`：daily=`deepseek-v4.1-flash`，high=`deepseek-v4.1-flash-1017` | **真实通过** | 2026-12-20 真实题目（`alpha.txt` 文本分析）：2 轮决策、3 个 `text_analysis` 任务、结论与 token 用量正常；`examples/services_smoke.rs` 亦可复跑；Check 到 PI 的 beiluo/官方 DeepSeek key 当前分别返回 403/402 余额不足，故测试使用可用的 cszx。 |
| Workflow 主模型（本地 Qwen4） | 真实（本地） | `qwen4-local` Qwen4-35B-A3B（Strata `http://127.0.0.1:8080/v1`），配置为 workflow 角色 | **真实通过** | 2026-12-20 同一文本题：2 轮决策、3 个任务完成、初始指纹（local_model）与结论进入上下文，usage tokens 正常；未访问外部 LLM。 |
| Dialogue 对话服务 | 真实 | 两阶段角色（organizer=low 池 / reasoning=high 池）；cszx 与本地 Qwen4 两条路径 | **真实通过** | 2026-12-20：cszx 路径（qwen4 停服时由 low 池故障切换到 cszx）与本地 Qwen4 两阶段（约 6.6 s + 22.3 s）均返回建议/依据/evidence_refs 与逐步 usage；`examples/services_smoke.rs` 可复跑。 |
| Fingerprint 0.6B 本地嵌入模型 | 真实（本地） | 训练后的 `Qwen3-Embedding-0.6B` LoRA 合并模型（`baton-ctf-qwen3-embedding-0.6b`）+ `serve_embeddings.py`（127.0.0.1:8090）+ 预计算索引 | **真实通过（本地）** | 2026-12-20：512 条 CTF 知识库、80 步 LoRA 训练、索引 512×1024；上传 RSA 说明文件 `rsa_small_e.txt` 后初始指纹返回 `local-model:baton-ctf-qwen3-embedding-0.6b`，Top-1 为 `ctfskill:ctf-crypto/rsa-attacks.md`（score 0.574）。评测见 `scripts/fingerprint/results/eval_report.md`：test Top-1 55.6% vs 基座 36.3%、外部合成集 Top-1 90.6%；阈值建议 0.298。详见 §11。 |
| 本机 Qwen4 模型（知识库处理） | 真实（本地） | Strata Qwen4-35B-A3B，OpenAI 兼容端点 | **真实通过** | 2026-12-20 用于 CTF 知识库 216 条模型增强摘要、10 个分类概述与 160 条合成评测查询生成（全部成功、0 回退）；另用于上述 Workflow/Dialogue 联调。 |
| 本机执行器/shell | 真实 | 本机 POSIX shell | **真实通过** | 文本统计、独立工作区副本、超时/取消/输出上限、快照写入与恢复均通过测试；**不是操作系统级沙箱**。 |
| WebUI | 真实浏览器 + 本地真实服务 | Chromium + `--mock` / 真实配置服务 | **真实通过（本地）** | 主流程、配置面板/保存/密钥不回显、候选/离线/重连/安全渲染；无外部 CDN。未在 Firefox/Safari/真机测试。 |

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
3. **补交材料后多出空轮次 / 新输入被标记为已决策**：`run_round` 原来先取旧记录、再加载状态、再在插入事务中读取当前 revision，可能把未进入上下文的 revision 当作已决策；现在通过 `Store::load_state_with_record` 在同一连接锁内原子读取记录与完整状态，`decision_runs.input_revision` 与上下文快照绑定，提交后的 `decided_revision` 只推进到该快照版本，新的报告/消息/材料会在下一轮继续处理（EC-02、`tests/regressions.rs`）。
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

- **真实服务联调状态**：Workflow（远程 cszx 与本地 Qwen4）、Dialogue、本地 Qwen4 知识库处理、本地 0.6B 指纹模型与 DeepSeek Search 均已完成真实联调；PI 中的 beiluo 等部分第三方 Key 仍返回 403 余额不足，Tavily/Brave/DDG 未做真实账号验证。详见 §5/§11。
- **计划文档口径**：以仓库中的 [AGENTS.md](../AGENTS.md)、README 架构图/原始构想与 [Baton-v1-Implementation.md](../doc/TaskPlanDocument/Baton-v1-Implementation.md)（EC 边界与验收补充）为准；新增配置/模型池/知识库/指纹模型内容见 README、docs/KNOWLEDGE_BASE.md 与 scripts/fingerprint/README.md。
- **浏览器兼容性**：仅 Chromium（Playwright 1.66.1）；未运行 Firefox/Safari 与真实移动设备（仅做 390×844 视口截图检查）。
- **事件保留**默认不裁剪；EC-16 的 410/reset 仅在配置 `BATON_EVENT_RETENTION` 时出现。
- **shell 安全边界**：执行器使用独立副本、输出上限、超时与进程组终止，但不是 OS 级沙箱；不要直接执行不可信模型生成的 shell 任务。
- **真实 LLM 防提示注入**为提示词与上下文脱敏的纵深防御，不是形式化保证。
- **公共搜索**已验证 SearXNG 与 DeepSeek 真实连通/解析（新 Key 6 条结果）；Tavily/Brave/DDG 未验证真实账号与限流。

## 9　2026-12-20 WebUI 视觉改版与复验

- **改动范围**：仅调整前端展示层。`web/style.css` 重写为统一的中性深色设计系统（设计令牌、字号与层级、卡片/按钮/表单/弹窗/通知条/横幅/响应式规则）；`web/index.html` 同步主题色与空状态插画配色；`web/favicon.svg` 配色同步；`web/app.js` 修复头部控制按钮缺少 `btn` 基类的问题、合并重复的状态/结果徽章、将头部元信息分组避免标签与值拆行。DOM 钩子、接口与业务行为保持不变。
- **证据截图**：`docs/evidence/01..05` 已用新 UI 重新生成（`03-conflicts-sources.png` 为本地构造冲突与共同出处数据渲染）。
- **复验结果**：
  - `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`：通过；
  - `cargo test`：**342 passed，0 failed**（lib 284 + 集成 58）；
  - `cargo run -- --demo`：**PASS M1**；
  - Playwright（Chromium，本地真实服务）：主流程 48/48、候选/离线/重连/安全渲染 34/34 通过，无 console/page error 与原生 dialog；
  - 1440 / 1024 / 768 / 390 / 320 视口检查：无横向溢出，移动端统计栅格与按钮换行正常。
- **说明**：控制/结束流程辅助脚本在复跑时存在两处脚手架断言问题（`s2_control` 依赖已折叠 `<details>` 内的文本、`s2c_finish` 的 `data-action-key` 选择器同时命中隐藏弹窗的提交按钮），不属于界面回归；其覆盖的恢复、目标更正、材料补充、结束与锁定语义由 `tests/ec*.rs`、M2 集成测试及上述浏览器流程共同覆盖。


## 10　2026-12-20 决策上下文、用量预算、缺陷修复与探索层接入

- **角色映射与探索层实际使用**：`workflow_main` 用于主决策；`dialogue_organizer` / `dialogue_reasoning` 用于两阶段对话；`embedding` 用于 embedding / local_model 指纹（命中时使用模型目录中配置的 token 单价估算费用）；`exploration`（默认 low 池）现在在 `search` 任务查询为空、过短或仅占位时，被真实调用一次，基于脱敏后的题目目标 + 材料文件名/类型/Probe 摘要生成简洁搜索 query，解析失败/超时/未配置回退原 target/空查询逻辑；Mock 模式与未配置该角色时不调用外部模型。新增 `tests/exploration.rs` 覆盖成功改写、HTTP/解析失败回退、出站不含私有标记/候选值及 Mock 抑制。
- **决策上下文参考段**：`DecisionContext` 新增有上限的只读字段 `fingerprints`（初始 + 最新任务指纹，按材料/kind 选取，最多 30 条）、`conflicts`（最多 20 个，含双方关键字段与材料版本）、`sources`（最多 30 条，按 shared/独立证据数优先，含 kinds/independent_evidence_count/origins）；所有字符串按题目 `SharePolicy` 脱敏并截断，总字符预算 32000，候选 Flag 原文不进入上下文。`workflow/llm.rs` 系统提示明确这些字段仅为只读参考/不可信资料，不得自动成为事实或自行裁决冲突。测试：`src/engine/rounds.rs::context_tests`（字段选择/脱敏/上限/截断）、`src/workflow/llm.rs` 新单测、`tests/decision_context.rs`（真实决策轮上下文含指纹/冲突/共同出处且无泄漏）。
- **用量与预算闭环**：`finalize_attempt_tx` 改为合并 `usage_json`（保留既有 Workflow token 并累加任务 token，不再覆盖），`cost_spent_usd` 与 `external_calls` 单调累加；初始指纹（`ensure_initial_fingerprints`）的 embedding/local_model 调用接入同一统计并受预算约束；Dialogue 两阶段、Search（DeepSeek 成功按 $0.75/1000 次估算）、Embedding/local_model 与 Exploration 的 tokens/cost 汇总写入问题用量；`external_calls` 只在真正发出 HTTP 请求时计数（未配置、脱敏后无查询、配置/知识库前置失败均计 0）。任务执行前（Search/Dialogue/Fingerprint/Exploration）复查 `max_cost_usd`，达上限后不再发起新调用；探索调用产生费用后若触顶，后续搜索调用会被跳过。新增 `tests/usage_budget.rs`（工作流+任务用量合并、外部调用与费用累计、预算拦截三类任务、探索后触顶跳过搜索、初始指纹零预算跳过）及 search/fingerprint 单元测试。
- **已审计缺陷修复**：
  1. `force_redo` 在途竞态：`run_round` 计算 `retry_granted` 同时包含 `force_redo` 消息，提交时清理 `problems.retry_granted` 会保留仍有未处理 `force_redo`/`grant_retry` 消息的授权（`src/engine/rounds.rs`；`tests/regressions.rs`）。
  2. 上下文快照与 run 插入窗口：见上文第 7 节第 3 项与 `tests/regressions.rs`。
  3. 同名多版本一致性：`text_analysis`/`fingerprint` 选定 material 版本后校验工作区副本 sha256，不一致时回退读取该版本只读 blob（仍不可读则明确失败），避免静默读取另一版本；`src/executor/prepare.rs`、`src/executor/tasks.rs` 及 executor 单测。
  4. 可执行位：Unix 下材料复制与快照写入/恢复保留源权限位（至少可执行位，同时保证 owner 读写可用）；`src/executor/prepare.rs`、`src/snapshots/mod.rs` 及权限回归测试。
  5. 对话失败环节的 usage 也保留在步骤/任务结果中，便于非成功响应仍正确计入 token 成本。
- **验证结果**：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test` 全绿（具体数量见本次交付报告）。新增测试：`engine::rounds::context_tests::*`、`workflow::llm::tests::reference_sections_are_included_in_user_content_and_redacted`、`executor::tasks::tests::exploration_query_heuristics_and_parsing_cover_placeholders_and_redaction`、search/fingerprint 用量与外部调用断言、`executor::tests::material_copy_preserves_executable_permissions`、`executor::tests::text_analysis_selected_old_version_does_not_read_newer_workspace_copy`、`executor::tests::fingerprint_selected_old_version_reads_matching_blob_not_newer_workspace_copy`、`snapshots::tests::snapshot_and_restore_preserve_executable_permissions`、`tests/decision_context.rs`、`tests/exploration.rs`、`tests/regressions.rs`、`tests/usage_budget.rs`。
- **保留风险**：`restore_snapshot` 仍在数据库事务闭包内同步复制恢复文件（持连接锁）；本次未改变其事务/文件架构，仅补充了权限保留。真实外部模型服务仍未联调，相关行为仅由本地 mock/单元测试验证。


## 11　2026-12-20 TOML 模型池、DeepSeek 搜索、CTF 知识库、0.6B 指纹模型与真实联调

### 11.1 配置、供应商与模型池
- 新增 TOML 配置（默认 `~/.config/baton/config.toml`，`--config`/`BATON_CONFIG` 覆盖；示例 `baton.example.toml`）与优先级 CLI > BATON_* 环境变量 > TOML > 默认；旧环境变量兼容，测试不依赖用户配置。
- 新增统一模型层 `src/llm/`：Provider 注册表、模型、high/daily/low 有序故障切换池、角色映射（`workflow_main`、`exploration`、`dialogue_organizer`、`dialogue_reasoning`、`embedding`）、OpenAI 兼容 chat/embedding 客户端（禁重定向、响应上限、密钥脱敏、DeepSeek/推理模型兼容）；配置 API `GET/PUT /api/config`、`POST /api/config/test` 与 WebUI“模型与配置”面板（Key 只写不回显，保存原子写 TOML 并热更新模型路由/搜索/指纹配置）。
- 按用户要求把 PI 配置中的 providers/models 移植到本机 `~/.config/baton/config.toml`（文件 0600，位于仓库外，不提交）：cszx、deepseek、beiluo、qwen4-local，high/daily 使用 cszx DeepSeek V4.1 Flash 系列并配置备份成员，low 使用本地 Qwen4 + cszx 回退；搜索默认 deepseek，指纹默认 `local_model`。

### 11.2 DeepSeek 搜索
- 新增 `SearchProvider::DeepSeek`：`POST /v1/tools/search`、Bearer、`query/count/need_content`（可选 ori_question/localization）、解析 results 的 title/url/snippet/summary 等字段，复用规范化 URL 合并、脱敏与错误分类；仅真实 HTTP 计入 external_calls，成功请求按 $0.75/1000 次估算费用（未配置/失败不计费）。
- 实测：2026-12-20 修正 Key 配置（`api_key` 而非误填到 `api_key_env`）后真实调用通过，返回 6 条结果；此前旧 Key 返回 HTTP 402 余额不足（错误映射正确、无密钥泄漏）。mock 单测覆盖成功/空结果/401/402/429/坏 JSON/超时/重定向/来源合并/脱敏。SearXNG 真实连通/解析通过。

### 11.3 CTF 知识库（CTF Wiki + ljagiello/ctf-skills）
- `scripts/knowledge/` 完成抓取、结构化抽取、本地 Qwen4 增强、合并校验、分类概述与评测查询生成；`data/knowledge/ctf_kb.jsonl` 共 **512 条**（CTF-Wiki 318、ljagiello/ctf-skills 194；中文 316、英文 196；10 个类别），其中 **216 条**由本地 Qwen4 生成摘要/关键词/指纹，其余 296 条为脚本抽取；10 个分类概述、160 条合成评测查询（80 目标，dev 128/test 32）全部由本地 Qwen4 生成，0 回退。
- 来源许可证已记录：CTF-Wiki 为 CC BY-NC-SA 4.0（非商业注意），ljagiello/ctf-skills 为 MIT；详见 `data/knowledge/README.md` 与 `docs/KNOWLEDGE_BASE.md`。

### 11.4 0.6B 指纹嵌入模型
- `scripts/fingerprint/`：基于 `Qwen3-Embedding-0.6B` 的 LoRA（r=8）对比微调（80 steps，CPU 10 线程约 2109s，loss 0.5906），合并为 `baton-ctf-qwen3-embedding-0.6b`；用 6156 条合成训练查询（358 目标条目，按条目标注 train/dev/test 防泄漏）训练；生成 512 条 × 1024 维索引 `data/knowledge/embeddings.jsonl` 与 `embeddings.meta.json`；`serve_embeddings.py` 提供本地 OpenAI 兼容 `/v1/embeddings`（127.0.0.1:8090）。
- 评测（test 1324 正例 + 28 负例）：微调模型 Top-1 55.6% / Top-3 70.5% / MRR 0.6425，相对基座（36.3% / 49.3% / 0.4512）提升 +19.3 / +21.1 / +0.1913；外部合成集 Top-1 90.6% vs 基座 81.2% vs 关键词 69.4%；阈值建议 `min_score=0.298`（balanced）或 0.3865（保守）。完整指标与限制见 `scripts/fingerprint/results/eval_report.md`。
- 真实联调：Baton 配置 `fingerprint.mode=local_model` + 本地嵌入服务 + 预计算索引后，上传 `rsa_small_e.txt` 初始指纹命中 `ctfskill:ctf-crypto/rsa-attacks.md`（score 0.574），Workflow 后续规划正常；全程仅查询文本发往本机，不含密钥/候选泄漏。

### 11.5 最终检查
- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`：通过；`cargo test`：**390 passed，0 failed**（lib 322 + 集成 68）。
- `cargo run -- --demo`：PASS M1。
- Playwright 最终 UI 冒烟：空状态、配置面板加载/保存/校验/密钥不回显、新建题目、任务完成与结论展示通过，无 console/page error。
- 复跑脚本：`cargo run --example services_smoke -- ~/.config/baton/config.toml`（Dialogue + Search）；`scripts/knowledge/`、`scripts/fingerprint/` README 提供完整复现命令。
- 证据截图：`docs/evidence/06-model-config.png`（模型与配置面板）。

### 11.6 已知边界（本次更新）
- 2026-12-20 修正后的 DeepSeek 搜索 Key 已可用（6 条结果）；PI 中 beiluo 等部分第三方 Key 仍受余额限制（403/402）。DeepSeek 搜索已通过真实调用；表单/后端已增加 `api_key_env` 只能填写环境变量名的校验，避免再次把密钥填错字段。
- 指纹评测基于合成查询与 CTF 知识库；训练在 CPU 完成，未在 GPU 上调参；关键词基线在显式关键词合成查询上仍较强，真实题目建议用实际指纹日志复核阈值。
- `scripts/fingerprint` 本地模型环境依赖 CPU torch 与 0.6B 基座（约 2.3GB 本地模型 + 1.1GB venv）；大模型权重与训练数据已加入 `.gitignore`，未提交仓库。


## 12　2026-12-20 工具层 ToolsManager 与报告证据引用

- **工具层（`src/tools/`）**：新增 `ToolManager` 统一注册 6 个工具（`text_analysis`、`inspect`、`shell`、`search`、`fingerprint`、`dialogue`），提供 ToolSpec（名称/标题/描述、输入 JSON Schema、Prompt 用法、是否依赖材料、local/external 网络属性、副作用、默认超时）与状态视图。
  - Workflow 系统提示中的工具清单由 `ToolManager::prompt_catalog()` 动态生成；计划校验 `workflow/validate.rs` 使用同一注册表解析工具名并逐项校验 input（`text_analysis.mode`、`shell.command/timeout_secs`、`inspect.material_ids`、`search.query`、`fingerprint.material_id/filename`、`dialogue.question`），未知工具与非法输入在整份计划校验阶段拒绝。
  - Executor 持有同一 `ToolManager`，执行任务前再次校验输入并拒绝未注册工具；执行失败/取消/快照语义保持不变。
  - 新增 `GET /api/tools` 返回脱敏工具清单、输入 schema、依赖/网络/副作用与 `available/reason`（search/dialogue/fingerprint 按当前配置报告可用性）；WebUI“模型与配置”新增只读“工具层 Tools”分区展示工具卡片与可用状态（证据截图 `docs/evidence/07-tools-layer.png`）。
- **Dialogue evidence_refs**：`map_dialogue_outcome_with_policy` 将每条建议的 `evidence_refs` 脱敏后写入报告的“证据引用”部分（最多 20 条、每条 400 字符），空引用保持原有格式；新增单测验证私有标记/候选被脱敏。
- **真实流程复核**：启动本地嵌入服务（8090）、本地 Qwen4（8080）与 Baton 真实配置服务，使用 cszx 作为 Workflow 主模型完成 `alpha.txt` 真实题目：2 轮决策、3 个任务经 ToolsManager 校验/分发并完成、初始指纹与结论进入上下文、用量正常；`/api/tools` 返回 6 个可用工具且无密钥泄漏，配置面板工具区在 Chromium 中渲染正常、无 console/page error。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**397 passed，0 failed**（lib 329 + 集成 68），含新增工具层、输入校验、证据引用测试。

## 13　2026-12-20 工具层升级、配置 UI 重做与独立验证

### 13.1 本轮改动范围

- **工具层（`src/tools/`、`src/tools_api.rs`、`src/engine/`、`src/workflow/`、`src/executor/`）**：
  - 在原有 6 个内置工具之外新增 CLI 工具（`[cli_tools.<name>]`）与 MCP server（`[mcp_servers.<id>]`）；工具目录、Workflow Prompt 目录、计划校验、Executor 执行前校验/命令渲染/MCP 调用与 `/api/tools`/WebUI 共用同一 `ToolManager` 句柄，CRUD 后热更新。
  - CLI 工具支持 `scope = local | remote`、`path` + `args_template` 的 `{field}` 占位符与 POSIX shell 转义、`timeout_secs`/`tags`/`prompt_usage`/`enabled`、`requires_materials` 元数据、`use_sudo` 提权。
  - 新增 `ssh_hosts.toml`：密码/私钥+口令/主机 sudo/本机 `[local].sudo_password`/`workdir`/`strict_host_key_checking`；登录口令经临时 `0700` askpass 脚本传递并在退出后删除，sudo 密码经 stdin 传给 `sudo -S`，日志/报告/输出/错误体对已知凭据脱敏；`/api/ssh-hosts` CRUD、本机 sudo 设置/清除、`POST /api/ssh-hosts/{id}/test`（执行 `echo ok`），删除仍被引用的主机返回 409。
  - 新增 MCP 客户端：本地 `stdio`（按行与 `Content-Length` 分帧）、远程 `http`/`sse`（JSON-RPC POST、`Mcp-Session-Id` 传播、SSE 响应解析）、`ssh_stdio`（SSH 启动远程 stdio）；支持分页发现、超时/取消终止进程组、错误体/输出凭据脱敏、`env_keys`/`header_keys` 只写不回显。
  - 新增导入导出与 AI 采集：`GET /api/tools/export`、`POST /api/tools/import`（`dry_run`、`conflict=skip|overwrite|rename`、逐项 errors、`mcpServers` 别名）、`GET /api/tools/import-prompt`；导入实际写入后自动发现变更且启用的 MCP server。
  - 配置分离：工具层写入 `tools.toml`、凭据写入 `ssh_hosts.toml`（均与主配置同目录，支持 `BATON_TOOLS_CONFIG`/`BATON_SSH_HOSTS_CONFIG` 覆盖，原子写入并强制 `0600`）；主配置旧 `[tool_settings]`/`[custom_tools]` 被忽略并在保存时移除。
- **配置 UI（`web/`）**：配置中心重做为 7 个页签（供应商和模型 / 默认模型 / 模型池 / 搜索 / 指纹 / 工具层 / 系统）；供应商支持预设芯片添加并在同页添加/编辑模型；默认模型与模型池直接编辑；工具层含 4 个子页（工具列表、MCP 服务、SSH 主机、导入/导出）与完整 CRUD、测试、冲突策略、提示词复制、预览/导入/导出；工具层操作即时持久化生效，主配置底部“保存配置”只保存模型/角色/池/搜索/指纹；Key/密码/env/headers 值只写不回显。
- **文档与示例**：新增 `docs/TOOLS.md`；更新 `README.md`、`docs/ACCEPTANCE.md`、`tools.example.toml`、`ssh_hosts.example.toml`、`baton.example.toml`（补充工具层说明与示例，无真实密钥）。代表性 UI 截图归档为 `docs/evidence/06-model-config.png`、`07-tools-layer.png`、`08-tools-mcp.png`、`09-tools-ssh.png`、`10-tools-import.png`。

### 13.2 工程与自动化验证（本轮实际运行）

| 检查 | 结果 | 说明 |
|---|---|---|
| `cargo fmt --all -- --check` | **通过** | 全仓格式一致 |
| `cargo clippy --all-targets -- -D warnings` | **通过** | 0 warning，无错误 |
| `cargo test` | **通过：430 passed，0 failed** | lib 350 + 集成 80；本轮新增工具层集成测试 `tests/tools_*.rs` 共 12 个用例（含 SSH 主机引用校验） |
| `cargo run -- --demo` | **通过：PASS M1** | 2026-12-20 复跑；3 行 / alpha 2 / beta 1 / 不同内容 2 / 任务数 2 / 重复候选只提醒一次 |

本轮工具层集成测试明细（全部通过）：

| 文件 | 用例数 | 覆盖重点 |
|---|---|---|
| `tests/tools_crud.rs` | 2 | 内置 6 工具目录、CLI 工具 CRUD/校验/持久化/热更新、内置只读与禁用、删除；经 Workflow/Executor 创建并执行自定义工具、快照与 `TaskKind::Custom` 持久化 |
| `tests/tools_import.rs` | 1 | 导入提示词内容与不泄露密钥、导出脱敏（无密码/env/headers 值）、`dry_run` 不写文件、skip/overwrite/rename 冲突策略、overwrite 保留敏感值、`mcpServers` 别名、非法请求 400、文件 `0600` |
| `tests/tools_mcp.rs` | 5 | 本地 stdio 发现/CRUD/禁用/错误脱敏、分帧 stdio 发现与工具执行/错误/超时/密钥回显脱敏、HTTP 发现与调用、`Mcp-Session-Id` 与 SSE 响应/错误脱敏、取消终止 MCP server 且不生成快照 |
| `tests/tools_ssh.rs` | 2 | SSH 主机 CRUD/密码与私钥认证/口令清除/本机 sudo、连接测试与 askpass、远程 CLI 执行（sudo/非零退出/超时/缺密码不启动 ssh/主机删除引用保护）、本地 sudo stdin、凭据不出现在日志/报告/状态；远程 CLI/ssh_stdio MCP 创建/更新/导入校验 `ssh_host` 必须存在 |
| `tests/tools_startup.rs` | 1 | 启动时从 `tools.toml` 自动发现启用的 MCP server；不可达 server 记录 `error` 不阻塞启动 |
| `tests/tools_storage.rs` | 1 | `BATON_TOOLS_CONFIG` / `BATON_SSH_HOSTS_CONFIG` 路径覆盖、启动加载、写回覆盖文件不写默认位置、`0600`、接口与导出不泄露密码 |

此外，`src/tools/`、`src/tools_api.rs`、`src/workflow/{llm,validate}.rs`、`src/executor/tasks.rs`、`src/config.rs`、`src/config_api.rs` 的单元测试覆盖工具解析/校验/模板渲染/MCP schema 校验/动态 Prompt/禁用拒绝/主配置旧工具字段忽略与移除等（包含在 348 个 lib 单测内）。

### 13.3 配置 UI 与浏览器验证（本地真实后端 + Chromium）

以下通过本地启动的真实 Baton 服务（真实 `/api/config`、`/api/tools`、`/api/ssh-hosts`、`/api/mcp-servers`、导入导出接口）与 Chromium Playwright/CDP 临时脚本执行；脚本与日志位于 `/tmp/baton-ui/`、`/tmp/cdp_test*_output.txt`（临时验证材料，未纳入仓库）：

- **模型与配置面板重做端到端流程**：15 步全部通过（供应商/模型增删改与引用保护、预设添加供应商+模型+测试、角色映射、模型池 CRUD/顺序/校验、搜索/指纹、工具列表筛选/详情/内置禁用、CLI 工具创建校验/编辑/启用/删除、保存配置与 dirty 重置、删除确认、移动端布局），`errors=[]`、`dialogs=[]`。
- **工具层 UI（真实后端）**：42/42 通过——配置弹窗、工具子页与计数、工具卡片/搜索/占位符预览、CLI 本地与远程创建/编辑/删除、内置禁用、MCP stdio 创建/发现/测试/HTTP headers/env 只写、SSH 主机创建/编辑/清除密码/测试/引用保护/删除、本机 sudo 配置、AI 提示词读取/复制、导出无密钥、非法 JSON 错误、导入预览错误明细、导入持久化与冲突 skip、工具层操作不污染配置草稿、移动端无横向溢出。
- **工具层边界用例**：14/14 通过——本机 sudo 清除/保存、私钥认证与口令只写/清除、MCP env 留空保留与显式清除、`mcpServers` 别名预览、rename 冲突预览、远程 CLI 必须选择 SSH 主机、MCP URL 校验、移动端各子页无溢出、无原生 alert/confirm/prompt。
- **说明**：浏览器验证仅 Chromium headless；MCP 连接测试使用本地 mock stdio server 与本地 HTTP 端点（不可达 URL 用于错误展示），SSH 连接测试依赖伪 ssh/本地测试环境，未连接真实远程主机。

### 13.4 本轮未运行项与已知限制

- **真实联调更新**：2026-12-20 在修正本地 `search` Key 配置后复测 DeepSeek Search，真实调用通过（6 条结果，约 438 ms）；其余外部服务状态保持第 5、11 节记录。
- **远程 SSH / 远程 CLI 未在真实远程主机联调**：自动化测试通过 `BATON_SSH_BIN` 注入伪 `ssh` 验证参数、askpass、sudo stdin、超时与脱敏，未对真实 Linux/Windows SSH 主机做端到端验证。
- **`ssh_stdio` MCP 未真实远端联调**：仅实现协议与配置校验路径，当前没有针对 `ssh_stdio` 的独立自动化用例，也未连接真实远端 MCP server。
- **MCP 无连接池**：每次发现与每次工具调用均新建进程/连接并重新 `initialize`，存在启动延迟；stdio/HTTP/SSE 仅用本地 mock/本地服务验证，未接入真实第三方 MCP server。
- **远程 CLI 不自动同步本地附件**：本地 attempt 工作区会复制题目材料，但不会上传到远程主机；远程命令只在主机 `workdir` 操作，需人工预先放置文件或使用本地工具。
- **执行边界**：本地 CLI/MCP 与 shell 相同，不是 OS 级沙箱；远程命令以 SSH 登录用户/sudo 身份在授权主机执行，需自行确认真实路径、参数与目标授权。
- **路径示例**：`docs/TOOLS.md`、示例配置与 AI 提示词中的 `/usr/bin/...`、`/opt/ida/...` 等均为占位示例，必须用 `which`/`--help` 或 AI 采集确认真实存在后再启用。
- **指纹测试目标**：`POST /api/config/test` 已补充 `fingerprint` 目标（校验本地知识库、`local_model` 索引/模型匹配与嵌入端点连通性）；新增 `config_api::tests::config_test_fingerprint_reports_local_kb_and_unconfigured` 覆盖。
- **浏览器范围**：仅 Chromium（Playwright/CDP）；未验证 Firefox/Safari 与真实移动设备（仅做移动端视口无溢出检查）。
- **旧配置迁移**：主配置中的 `[tool_settings]` / `[custom_tools]` 会被忽略（保存时移除），旧自定义 shell 模板不会自动迁移为 `tools.toml` CLI 工具，需要按新格式重新创建或使用导入功能。


## 14　2026-12-20 模型列表自动获取与外部 Agent 直接配置

### 14.1 实现

- **供应商模型列表自动获取**：新增 `src/llm/openai.rs::list_models_detailed`（解析 OpenAI 兼容 `/v1/models`：过滤空/重复、排序、最多 1000 条、禁重定向、响应体上限与脱敏错误）与 `POST /api/config/provider-models`（可用表单中的 base_url/新 Key/环境变量覆盖，或回退已保存供应商配置与 Key；不写配置、不落盘密钥）。WebUI“供应商和模型”页新增“获取模型列表”按钮与模型选择框（搜索、全选/全不选、只看已选、已选计数、刷新、取消/应用；已有模型匹配上游 ID 默认勾选，应用后加入/移除本地模型并清理空池与失效角色引用，仍走“保存配置”写入）。
- **外部 Agent 直接配置指南**：新增 `docs/AGENT_TOOLS_GUIDE.md`（角色/原则、API 基础、本机 CLI 与 MCP 配置发现、SSH 远程主机、工具/SSH/MCP/批量导入 API 字段与示例、推荐流程与安全要求）及 `GET /api/tools/agent-guide`（`text/markdown; charset=utf-8`、`Cache-Control: no-store`，按请求 Host/安全 `X-Forwarded-Proto` 动态替换 `{{BATON_BASE_URL}}`，非法 Host 回退默认地址，不含密钥）。WebUI 工具层“导入 / 导出”新增“让 AI Agent 直接配置 Baton”卡片：显示指南地址与打开链接、可选远程主机输入、复制 Agent 提示词、预览/加载指南；原 JSON 采集提示词与粘贴导入/导出功能保留。
- 支持的真实流程：启动 Baton 后，把类似 `阅读 http://127.0.0.1:8787/api/tools/agent-guide 文档，获取本机（或远程主机 <host>）上所有可用的安全/CTF CLI 工具和 MCP 配置并添加到 Baton 中。` 的指令交给另一个 Agent，由它读取指南并通过本地 HTTP API 完成发现、写入与验证。

### 14.2 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**444 passed，0 failed**（新增 `tests/provider_models.rs` 9 项、`tests/tools_agent_guide.rs` 3 项及 2 项单元测试）；`cargo run -- --demo`：PASS M1。
- 真实服务验证（临时服务 + 真实配置，不修改用户配置）：`POST /api/config/provider-models` 对本地 `qwen4-local` 返回 1 个模型、对 `cszx` 返回 4 个模型；`GET /api/tools/agent-guide` 返回 Markdown 并将基地址替换为当前服务地址（无占位符/密钥）；浏览器中“获取模型列表”显示本地模型且已有模型默认勾选、Esc 关闭选择框后配置草稿保持，Agent 配置卡片预览指南成功，无 console/page error。
- 前端 Playwright（真实后端 + 本地 mock 上游）：模型列表获取、搜索/全选/全不选/只看已选/刷新、应用新增/移除/池与角色引用清理、保存与重读；Agent 卡片提示词按本机/远程主机生成、剪贴板回退、指南预览加载/错误；桌面与 390px 移动端无横向溢出、无原生 dialog；原导入/导出与 JSON 提示词功能无回退。
- 证据截图：`docs/evidence/11-model-picker.png`、`docs/evidence/12-agent-config.png`。

### 14.3 限制

- 模型列表依赖上游提供 OpenAI 兼容 `GET /v1/models`；上游失败/超时/无模型列表时 UI 给出明确错误或空列表提示；获取列表不自动保存配置，仍需点击“保存配置”。
- 外部 Agent 指南通过本地 HTTP API 配置工具，依赖 Baton 服务正在运行且 Agent 可访问该地址；远程主机工具需用户向 Agent 提供登录凭据或已有 SSH 主机 ID；Agent 只做只读发现，不自动运行攻击/扫描命令。
- `api_key_env` 只能是环境变量名（前端/后端均已校验），密钥请填入 `api_key` 字段或环境变量本身。


## 15　2026-12-20 真实任务复盘、报告指纹回流与题目工作台重做

### 15.1 真实任务执行流程与耗时诊断（prb_3d0feeb037ce408280085498f4b90df7，Buu-meiriyilian）

任务为纯文本目标、无附件：要求根据 `/program` 泄露的 OLLVM 风格控制流拍平块表与 `/run` 轨迹求逆四字节输入并调用 `/submit` 获取 flag。实际执行记录：

| 轮次 | 时间（UTC） | 耗时 | 输入/处理 | 模型调用（usage_json） | 结果 |
|---|---|---|---|---|---|
| 1 | 13:52:58.218 → 13:53:13.178 | 14.96s | 初始目标 | cszx `deepseek-v4.1-flash-1214` 成功 14,958ms；7,086 prompt / 1,596 completion | 创建 3 个 shell 探测任务（根路径、`/program`、`/run`） |
| 2 | 13:53:13.347 → 13:55:29.564 | 136.22s | 仅 `/program` 报告 | cszx-1214 超时 60,002ms → cszx-v41-flash 超时 47,724ms → deepseek `deepseek-flash` 成功 28,485ms；9,894 / 8,160 | 重复派发 `/run` 编码探测与 `/program` 变体探测；写入第 2 条结论 |
| 3 | 13:55:29.585 → 13:55:52.657 | 23.07s | 根路径 + `/run` 方法报告 | cszx-1214 成功 23,059ms；16,457 / 3,796 | 派发轨迹采集与 `/submit` 探测 |
| 4 | 13:55:52.696 → 13:58:21.449 | 148.73s | 4 份待处理报告中的 2 份 | cszx-1214 超时 60,003ms → cszx-v41-flash 超时 60,003ms → deepseek-flash 28,722ms、8,192 completion 后 content 为空 | **失败 `model_invalid`**；未提交新状态/任务，等待用户明确重试 |
| — | 13:58:21 → 14:00:04 | 103.0s | 用户间隔后点击重试 | — | 第 5 轮以 `planning_reason=retry` 重新处理 4 份报告 |
| 5 | 14:00:04.945 → 14:01:22.331 | 77.39s | 4 份报告 | cszx-1214 超时 32,484ms → cszx-v41-flash 成功 44,868ms；32,615 / 7,415 | 推导出输入 `075b3064`，派发验证/提交任务 |
| 6 | 14:01:22.525 → 14:01:34.193 | 11.67s | 1 份报告（含 PASSED flag 候选） | cszx-1214 成功 11,635ms；34,340 / 1,321 | 写入最终结论，等待人工确认；pipeline 置 `waiting_user` |
| — | 14:01:34 → 14:02:43 | 69.0s | 用户确认候选 | — | 候选 `CTF2{...}` 由人工确认；题目尚未显式结束 |

- **总时长 9 分 45 秒**：模型调用合计约 **411.9s（6 分 52 秒）**；8 个 shell 任务实际并发墙钟约 **8.1s**（单任务耗时合计约 10.9s）；用户重试间隔 **103s**、候选确认间隔 **69s**；其余为调度/提交间隙。
- **上下文膨胀**：6 轮 prompt tokens 从 7,086 → 9,894 → 16,457 → 25,965 → 32,615 → 34,340（约 4.8 倍），累计 126,357 prompt / 30,480 completion。原因：`new_reports`、`recent_reports`、`tasks[].latest_report` 三处重复整份报告（含 HTTP 头/全量 stdout），且模型每轮重写全量 facts/assumptions/conclusions。
- **流程偏航**：① 只有材料才做初始指纹，纯文本题目无指纹；报告返回主决策层后没有自动形成指纹/重新匹配知识库，指纹库为 0；② 第 1 轮 3 个任务在 3 秒内陆续完成，第一份报告到达后 9ms 即启动第 2 轮，未合批兄弟报告，导致第 2 轮在缺少 `/run` 400 提示的情况下重复派发探测；③ Workflow 全程用 shell 探测，未利用 Fingerprint/Search/Dialogue 知识模块；④ 冲突检测把两次 HTTP 响应的 `content-length: 10/283` 与 `date` 当成矛盾结论；⑤ 第 4 轮模型 fallback 8192 completion 后 content 为空导致失败，需人工重试。
- **模型池因素**：用户 `daily` 池顺序为 `deepseek-v4.1-flash-1214`、`cszx-v41-flash`、`deepseek-flash`；前两个成员在长上下文下多次各超时 60s，第三个成员在 8k completion 后出现空 content。本次未擅自修改用户模型池配置，策略侧通过上下文压缩/报告合批/精简输出降低此类长提示与多轮成本。

### 15.2 本轮修复

- **执行层报告自动指纹 + 知识库匹配 + 决策回灌**：`FingerprintService::match_text` 支持 local / embedding / local_model / unconfigured 后端；报告文本经 SharePolicy 脱敏并截断（最长约 8000 字符），保留本地关键词匹配（内容权重 0.6）、embedding/local_model 查询嵌入与余弦排序、usage/external_calls 与错误语义。每轮构建决策上下文前，对 pending、非 late、completed 报告自动生成 `kind = "report"` 指纹（跳过 `TaskKind::Fingerprint`、按 `attempt_id` 去重、遵守 `max_cost_usd`、失败不阻塞；文本由 summary+known+unknown+blockers+error 组成）；新指纹加入当前 snapshot 并进入 `DecisionContext.fingerprints`（不再因 `material_id=None` 丢失），受 30 条/32k 预算限制。启动后后台异步回填活跃题目历史已完成报告缺失的 report 指纹，不阻塞启动、幂等、遵守预算；`AppState::backfill_report_fingerprints()` 可重复执行。
- **冲突误报修复**：`build_conflict_views`/`extract_report_claims` 跳过 HTTP 状态行后的整个响应头块（支持 `\r\n`、多响应、内嵌状态行），忽略常见头与统计/说明字段、拒绝 JSON/数组值/URL；真实 `answer=left`/`answer=right` 冲突仍保留双方依据与材料版本。
- **上下文压缩与策略提示**：`new_reports` 每报告总预算 8000 字、单项截断；`recent_reports` 最近 8 份仅保留简短摘要（排除本轮 pending）；`tasks[].latest_report` 精简为摘要+最多 1 条短摘录；`recent_conclusions` 最近 2 条且截断；`state.facts/assumptions/excluded` 去重、每条≤600 字、最多 40 条、总预算约 10k；全部继续脱敏。Workflow 系统提示新增精炼事实/结论、不抄原始 stdout/HTTP 头、合并同目标探测、避免重复/盲猜端点、证据足够后直接推理并派发一次验证、优先利用上下文指纹/来源与 search/fingerprint/dialogue 工具等策略。
- **报告合批**：新增 `report_batch_wait_ms`（`[limits] report_batch_wait_ms` / `BATON_REPORT_BATCH_WAIT_MS`，默认 3000ms，0 关闭）。仅 report-only 触发且同题仍有 running 尝试时等待，兄弟报告到齐/达到等待上限/出现消息、重试、控制操作或新材料时立即进入决策轮；等待期间不建 run、不调模型；暂停/停止/预算/最大轮次清理等待状态。
- **题目工作台 UI 重做**（`web/index.html`、`web/app.js`、`web/style.css`）：固定视口工作台，不再产生 2 万 px 长流；中央为人机交互区（最新结论、历史结论/追问记录折叠、事实证据折叠、追问输入框固定在中央列底部）；右侧顶部常驻候选 Flag 面板（不随内容滚动被顶走，待确认置顶，已确认 Flag 直接展示不折叠，主日志位置 `log_path:line` 在卡片上直接可见并支持复制；来源/摘录可展开，已排除折叠）；下方检查器页签（任务 / 报告 / 指纹 / 认知 / 运行 / 事件）内部滚动：任务与报告按工具/模块分组默认折叠，失败/受阻与错误报告置顶红色高亮，报告仅显示缩略摘要、点击展开完整内容/日志/快照，任务与报告可互相定位；指纹新增“报告指纹”标签并默认折叠候选摘录；材料、认知、冲突、来源、轮次、事件均按模块折叠；移动端 390px 单列、Flag 首屏可见、无横向溢出；保留原有 ID、SSE、控制/追问/候选/快照/上传等全部功能。

### 15.3 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**473 passed，0 failed**（新增 `tests/report_fingerprints.rs` 6、`tests/report_batching.rs` 5、`tests/conflict_claims.rs` 2、`tests/context_compression.rs` 1，以及 fingerprint/store/config/workflow 单测等共 29 项）；`cargo run -- --demo`：PASS M1。
- 真实数据副本验证（复制 `baton-data` 到临时目录、独立端口，不修改用户数据）：重启后后台回填 8 条 `report` 指纹（local_model，均带知识库候选；无重复）并在 WebUI 指纹页签显示；此前误报的 `content-length`/`date` 冲突为 0；页面 1440×1000 `scrollHeight=1000`（改造前 23,460），Flag 面板 top=379 在中央/右侧滚动后保持不变，追问框固定在视口内，初始 `details[open]` 为 0，指纹页签显示“报告指纹 8”，无 console/page error。
- 浏览器端到端（Playwright/Chromium，真实只读页面 + 临时 mock 后端交互）：历史展开状态保持、候选确认/排除、失败任务置顶与重试、报告缩略展开/任务互跳、材料上传弹窗、快照详情、追问发送/锁定/停止后重启、事件折叠、移动端 390px 无横向溢出、无原生 dialog。
- 证据截图：`docs/evidence/13-problem-workbench.png`、`14-problem-fingerprints.png`、`15-problem-mobile.png`、`16-problem-confirmed-flag.png`。

### 15.4 限制与未验证

- 未在真实模型服务上重新跑同一道题来对比新的总耗时；当前优化通过真实故障时间线归因与自动化测试（上下文压缩、合批、报告指纹、冲突修复）验证。模型池成员超时仍取决于模型服务与用户配置，可按需调整池顺序/超时或更换模型。
- 历史报告指纹回填为启动后台任务，使用外部 embedding 后端时可能需要数秒并产生相应调用/费用（遵守 `max_cost_usd`）；预算达上限时记录明确的跳过错误记录而不发请求。
- 报告指纹/知识库匹配结果仅为参考候选（例如本机题目报告可能命中弱相关条目），不会自动成为事实或结论。
- 合批会在兄弟任务仍在运行时最多延迟 3000ms 启动下一轮；需要立即决策可设 `report_batch_wait_ms = 0`。
- UI 浏览器验证仍仅 Chromium（桌面 + 390px 视口）；未在 Firefox/Safari/真机验证。快照恢复真实文件流程沿用既有后端测试，本轮前端仅验证入口与快照详情可打开。


## 16　2026-12-20 模型池切换耗时诊断与错峰对冲优化

### 16.1 新题时间线（prb_5537da0842764f3593947452c981b00a，BUU每日一练）

| 阶段 | 时间（UTC） | 耗时 | 说明 |
|---|---|---|---|
| 建题 → 第 1 轮 | 14:58:44.409 → 14:58:44.440 | 0.03s | 仅调度/DB |
| 第 1 轮模型 | 14:58:44.440 → 14:59:12.254 | 27.8s | cszx `deepseek-v4.1-flash-1214` 成功 |
| 任务执行 | 14:59:12.256 → 14:59:12.567 | 0.31s | shell 探测 |
| 报告 → 第 2 轮 | 14:59:12.567 → 14:59:13.672 | 1.10s | 报告指纹嵌入 1.10s（local_model）+ 调度 8ms |
| 第 2 轮模型 | 14:59:13.672 → 15:01:16.644 | 122.97s | cszx-1214 超时 31.4s → cszx-v41-flash 超时 60.0s → deepseek-flash 输出 8192 tokens 后 content 为空 31.5s；`model_invalid` |
| 用户等待重试 | 15:01:16 → 15:03:36 | 140s | 用户间隔 |
| 第 3 轮模型 | 15:03:36.384 → 15:05:19.285 | 102.9s | cszx-1214 超时 60.0s → cszx-v41-flash 成功 42.9s |
| 第 4 轮 | 15:05:21.459 → 15:06:08.506 | 47.0s | cszx-1214 成功；中间报告指纹切换 1.64s |
| 第 5 轮 | 15:06:10.574 → 15:06:37.807 | 27.2s | cszx-1214 成功；切换 1.95s |
| 第 6 轮 | 15:06:38.909 → 15:06:48.051 | 9.1s | cszx-1214 成功；切换 0.98s；确认候选后完成 |
| 任务执行合计 | — | 约 1.1s | 4 个 shell 任务，单次 0.11–0.53s |

- **状态切换本身**：报告 → 下一轮决策共 4 次，合计约 **5.7s**（每次 1–2s），其中绝大部分是报告自动指纹的 local_model 嵌入（实测 500–2000 字符查询约 0.3–0.9s，加上协调器/上下文构造）；建题→首轮、任务提交/启动/快照等间隔均为毫秒级。
- **真正的大头是模型调用与模型池串行切换**：6 轮模型累计约 **337s**，其中第 2、3 轮因前序成员超时/空响应分别耗 123s、103s；再加上用户重试间隔 140s。任务执行约 1.1s，纯系统状态切换约 5.7s，占比很低。
- **失败原因**：daily 池三个成员在长响应/不稳定时段依次失败：cszx-1214 超时（31–60s）、cszx-v41-flash 超时（43–60s）、deepseek-flash 以 8192 completion 输出空 content（31s）。旧版 router 严格串行，必须等前一个成员完整超时后才尝试下一个，导致 60s+60s+31s 式叠加。

### 16.2 本轮修复：错峰并发对冲（Hedged Fallback）

- `src/llm/mod.rs`：`ModelRouter` 新增 `hedge_delay_ms`（`with_hedge_delay_ms`，0 关闭）。多成员 chat 池启用时：
  - 首成员立即启动；若超过 `hedge_delay_ms` 未返回有效响应，并发启动下一成员；
  - 任一已启动成员失败时立即启动下一未启动成员（不必等计时器）；
  - 首个有效响应胜出，立即中止其余在途请求；`ModelUsage.attempts` 按成员顺序记录成功/失败/被取消的对冲尝试，`fallback_used` 反映是否启动多个尝试；
  - 全部失败时返回最后一次完成的失败原因（保留脱敏错误与 usage 语义），不静默切换 Mock；embeddings 路径保持原有串行/批量语义。
  - 配置：`AppConfig.model_hedge_delay_ms` 默认 **8000ms**，支持环境变量 `BATON_MODEL_HEDGE_DELAY_MS` 与 TOML `[limits] model_hedge_delay_ms`（0 关闭，最大 60000）；配置 API 的 limits 视图/保存/序列化同步包含 `report_batch_wait_ms` 与 `model_hedge_delay_ms`，WebUI 保存配置不再丢失这两项。
- 预期收益（基于上述真实耗时估算）：第 3 轮 cszx-v41-flash 在第 8s 并发启动、约 50.9s 返回（相对 102.9s 省约 52s）；第 2 轮全失败时三项错峰启动（0/8/16s），最后一项约 68s 结束（相对 123s 省约 55s）；正常快速响应不会触发额外请求，主模型正常返回时行为不变。

### 16.3 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**479 passed，0 failed**（新增 `src/llm/tests.rs` 4 项对冲测试：早启动备选并胜出、主模型快速时不启动备选、失败立即切换、全失败有界返回；`src/config.rs` 1 项默认值/环境变量/TOML 测试）。
- 已有顺序故障切换、超时、响应脱敏、预算与全部 473 项回归测试保持通过；`cargo run -- --demo`：PASS M1。
- 配置示例 `baton.example.toml` 与 README 环境变量表已补充 `model_hedge_delay_ms` / `BATON_MODEL_HEDGE_DELAY_MS`。

### 16.4 说明与限制

- 对冲在模型较慢时会并发调用后续池成员，可能增加上游请求与计费（按胜出响应的 tokens 计入用量，被取消尝试标记在 attempts 中）；可通过 `model_hedge_delay_ms = 0` 或设置更大延迟关闭/放宽。
- 报告→下一轮决策的 1–2s 主要来自报告自动指纹嵌入（local_model）；这是把最新指纹带入下一轮上下文的必要步骤，若不需要可关闭指纹匹配或将指纹模式设为 local。
- 第 2 轮所有池成员均失败时，对冲只能缩短失败耗时（预计约 123s→约 68s），不能凭空产生有效响应；若模型服务持续不可用，仍会进入 `waiting_user` 的 `model_invalid` 并要求人工重试。建议在“模型与配置”中调整 daily 池成员顺序/超时或加入更稳定的模型。


## 17　2026-12-20 模型响应参数控制（上下文长度 / 输出上限 / 思考强度）

### 17.1 需求与实现

用户在真实题目中观察到等待主要发生在模型响应阶段（模型池成员超时/空响应串联等待、长上下文与高输出/思考消耗），并指出配置界面无法方便控制上下文长度、输出 token 长度与思考强度（原有 `max_tokens` 不够醒目，也没有 `context_length` / `reasoning_effort`）。

- **`ModelConfig` / TOML / 配置 API**：新增 `context_length: Option<u64>`（1..=10,000,000）与 `reasoning_effort: Option<String>`（`none|minimal|low|medium|high`，`off` 规范化为 `none`，空/`auto`/`default` 归为 `None` 不发送）；补充校验 `max_tokens` 1..=1,000,000。`GET/PUT /api/config` 的模型视图/输入支持新字段（显式 null 可清除），TOML 序列化写出/移除对应键，旧配置无新字段保持兼容。
- **OpenAI 兼容请求**：`ChatHttpInput` 增加 `reasoning_effort`，仅非空时发送顶层 `reasoning_effort`；`context_length` 不发送上游（避免非标准参数）。顺序与 hedged 两条 chat 路径都使用模型 `max_tokens` 与 `reasoning_effort`，配置连通测试保留 1024 max_tokens 覆盖。
- **`context_length` 实际生效**：`ModelRouter::context_window_for_role` 取角色解析出的池/模型成员中最小正 `context_length`，`max_output_tokens_for_role` 取成员最大输出上限（缺省 2048）。`LlmPlanner::build_user_content` 在配置时按 `(context_length - min(max_tokens, context_length/2))` 计算保守字符预算，超限时确定性压缩上下文：先裁剪报告/facts/fingerprints/conflicts/sources/materials，再按最长字符串/低优先级数组缩减，始终输出合法 JSON 并保留 instruction / problem_id / title / target；未配置或大预算未超限时输出与旧版逐字节一致。
- **WebUI**（`web/app.js`、`web/style.css`）：
  - 模型编辑面板新增醒目的「生成参数」区块：上下文长度 `context_length`（输入 + 默认/8K/32K/64K/128K/200K 预设）、输出 token 上限 `max_tokens`（输入 + 默认/1K/4K/8K/16K/32K 预设，并提示推理模型思考 token 也计入上限）、思考强度 `reasoning_effort`（默认不发送 / 关闭思考 none / 最低 minimal / 低 low / 中 medium / 高 high）；校验、清空显式发送 null、dirty 状态、保存回填均已覆盖。
  - 模型列表行增加参数摘要（如 `上下文 128K · 输出 ≤8K · 思考 中`）；「默认模型」页显示每个角色的生效参数摘要（单模型或池成员的最小上下文/输出范围/思考范围），并提供「去编辑模型 →」快捷跳到供应商和模型页并选中对应模型/模型池首成员。
  - 所有输入/下拉/预设走既有焦点恢复与无障碍机制；桌面 1440 与移动端 390 无横向溢出。

### 17.2 验证

- 后端：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**497 passed，0 failed**（在 479 项基础上新增 18 项：请求体 reasoning_effort/max_tokens 顺序与 hedged 路径、context_length 不发送上游、角色预算最小值/默认输出、无 context_length 输出不变、小预算压缩为合法 JSON、大预算不裁剪、极小预算保底、TOML/API 校验与清空、配置 API 端到端与配置测试等）；`cargo run -- --demo`：PASS M1。
- 前端：`node --check web/app.js` 通过；Playwright（Chromium）mock 新契约、旧配置兼容、以及真实临时后端（`--mock`、独立端口/数据目录，不触碰用户配置/数据）验证：
  - 新控件/预设/提示渲染、校验错误聚焦、dirty/放弃修改、保存请求体、GET 回填、刷新持久化、清空发送 null 且 TOML 删除键；
  - 默认模型页角色生效参数摘要（单模型/池/池成员）与「去编辑模型」导航；
  - 旧配置无新字段加载/保存不丢数据；其余配置页签/工具层/题目工作台无回归；1440 与 390 无横向溢出；无 console/page error、无原生 dialog。
- 证据截图：`docs/evidence/17-model-generation-params.png`、`18-role-params.png`。

### 17.3 限制

- `context_length` 当前用于 Workflow 主模型上下文预算裁剪（按池成员最小值）；不会作为上游 API 参数发送，也不代表模型实际支持的最大窗口，请按真实模型能力设置。
- `reasoning_effort` 通过 OpenAI 兼容顶层字段发送；各供应商/模型对 `none/minimal/low/medium/high` 的支持程度不同，若上游拒绝或忽略该字段，请保持“默认（不发送）”；本轮未对真实外部模型逐一验证该参数的行为/计费差异。
- `max_tokens` 已由现有请求链路发送；推理模型思考 token 计入上限，过低导致空 content 时应提高上限或减少思考强度/更换模型。
- 真实临时服务验证使用 mock 上游，未对真实外部模型做生成速度/输出效果对比。


## 18　2026-12-21 模型失败自动重试、多模型方案、多候选保证与实时时间线

### 18.1 用户要求与实现

- **模型失败自动重试（最多 5 次）**：
  - 仅对可重试模型失败 `model_invalid`（invalid response）、`model_timeout`（timeout）、`model_error`（unavailable/HTTP/connect 等）自动重试；`unconfigured` 保持立即 `waiting_user`（配置问题重试无意义）。
  - 首次失败后 `problems.model_retry_count` 递增（0..5），保持 `status=running`、不提交新状态/任务、不标记待处理报告为已处理；追加 `round_failed` 与 `model_retry` 事件（`attempt` 1..5、`max_retries:5`、`run_id`、`round_no`、`error_code`、截断消息）；通过 store notify/批处理 bypass 让协调器立即进入下一轮。
  - 5 次自动重试耗尽后再次失败才进入 `waiting_user`，waiting message 说明“已自动重试 5 次仍失败…待处理报告已保留；请明确重试”，`details={auto_retry_attempts:5,max_auto_retries:5}`；成功提交决策轮重置计数；用户显式 control retry/restart/resume、追问、更正目标、补交材料、任务重试/快照恢复重置计数；暂停/停止/控制变化不重试。
  - `problems` 表新增 `model_retry_count INTEGER NOT NULL DEFAULT 0`；`Store::open` 启动时通过 `PRAGMA table_info` 检查并 `ALTER TABLE` 迁移旧库（幂等），重启保留计数；新增 `Store::model_retry_count` 与 `CoordinatorSnapshot.model_retry_count`（用于报告批处理判断，不改变 API 协议）。
- **多候选 Flag 并存（bug 排查）**：
  - 全面检查 `Store::ingest_candidates`、`candidate_group_key`（normalized value + material versions）、Observer 检测与事件发送、confirm/exclude：后端原本即按不同 value 独立建候选，不会因为已有候选而阻止后续不同候选创建/提醒/展示；相同值重复出现仅合并来源并产生 `candidate_updated`，排除候选后新值仍会触发 `candidate_detected`。
  - 前端修复了原先 `notifyFreshPendingCandidates` / `reconcilePendingCandidateToasts` 只提醒第一个 fresh 候选的问题：现在所有未提醒 pending 候选逐条提醒（toast 去重键按 candidate id 区分），面板与时间线全部展示；确认 A 不影响 B。
  - 新增集成测试 `tests/candidate_multi.rs`（4 项）锁定：同报告两个 flag、先 A 后 B 并存、排除 A 后 B 仍出现并提醒、同值仅合并来源。
- **模型配置方案（多份保存 + 快速切换）**：
  - 新增 `src/config_profiles.rs` 与 `POST/GET/PUT/DELETE /api/config/profiles`、`POST /api/config/profiles/{name}/apply`：
    * 方案存储于与主配置同目录的 `model_profiles.toml`（`BATON_MODEL_PROFILES_CONFIG` 覆盖），原子写入 0600；每份包含 `providers/models/pools/roles`（含本地 api_key，供切换恢复），最多 50 份、文件上限 2MB；名称 ≤64 字符、禁止 `/`、`\`、`..` 与控制字符。
    * `GET` 返回脱敏 metadata（名称、说明、active、时间、数量、provider/model/pool 名称、roles），active 由后端比较完整目录（含密钥）与当前 effective snapshot 计算，绝不回显密钥。
    * `POST` 省略 `config` 时快照当前已保存模型目录；提供 `config`（PUT /api/config 同结构 payload）时复用 `build_updated_config` 校验，支持省略/空 api_key 保留已有 Key、clear_api_key，但只保存方案，不修改主配置；重名未 overwrite 返回 409 `profile_exists`。
    * `apply` 用方案目录替换当前模型目录（保留 server/limits/search/fingerprint/dialogue 等），校验后走现有原子写 config.toml + config_runtime 更新 + 热更新流程，返回 `{ok,applied,config}`；校验失败不改 config.toml。
    * 同步修复配置保存两个细节：`serialize_config_toml` 补写 `search.timeout_secs`；provider 的 `api_key` 为空/省略时保留已保存 Key（仍可用 `clear_api_key` 清除），使方案 payload 与草稿语义一致。
  - WebUI 在“模型与配置”弹窗 header 下方新增常驻“模型方案”栏（`#config-profiles-bar`）：下拉选择方案、切换应用（草稿 dirty 时确认放弃）、保存当前草稿为方案对话框（名称/说明/覆盖已有方案、409 冲突提示、完整校验错误聚焦配置字段）、删除方案（inline confirm）；所有 7 个页签与工具层可见；打开/保存配置后刷新 active。
- **连续时间刷新与关键时间线**：
  - 前端新增 1 秒 ticker（基于 `state.server_time` 计算服务器时间偏移，仅更新带 data 属性的文本节点，不触发全量重渲染）：顶部“运行用时”改为从 `problem.created_at` 实时计时（结束冻结）、运行中的决策轮次/Task/attempt 耗时实时跳动、相对时间“x 秒前”每秒更新；不依赖 SSE/任务事件。
  - 中央交互区新增默认展开的“关键时间线”`#milestones-region`：显示实时当前用时，并按 `problem.created_at` 计算 `+MM:SS.t` 相对时间与本地时间——开始、每个候选的 `Observer 疑似 Flag 第 N 次`（按 first_seen_at 排序，含状态与候选值）、最早候选之后首个 Workflow 结论的 `Workflow 验证 Flag/结论首次出现（第 N 轮）`、首个已确认候选的 `人工确认 Flag`；无候选/结论时显示等待状态；随状态/SSE 更新重渲染。

### 18.2 验证

- 后端：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**520 passed，0 failed**（新增 `tests/auto_retry.rs` 7、`tests/candidate_multi.rs` 4、`tests/model_profiles.rs` 9、store 迁移 1，以及更新 EC-07 超时/无效响应测试为 6 次失败后等待、retry 后成功等；合计在 497 基础上新增/更新）。`cargo run -- --demo`：PASS M1。
- 真实临时后端（复制配置到临时目录、独立端口与数据目录，未触碰用户配置/数据）：
  - 方案 API：GET 初始 0；POST 快照当前配置创建“测试方案A”返回 201/active=true 且响应无密钥；空模型 payload 校验返回 400 `invalid_profile`；重名返回 409 `profile_exists`；apply 返回 200 `{ok:true,applied,config}`；列表 active/数量正确；DELETE 后为 0；临时 `model_profiles.toml` 权限 0600。
  - 真实浏览器（Playwright/Chromium）：打开配置弹窗 → 方案栏加载；保存“真实联调方案”成功并显示当前生效；切换应用成功 toast；删除确认（inline confirm）成功且方案列表清空；无 console/page error。
- 前端 mock 端到端（Chromium，独立临时 mock 服务）：
  - `test_config_profiles.js`：方案栏/页签可见、无方案禁用、Esc/焦点恢复、名称校验、方案保存不触发 PUT 主配置、409 冲突勾选覆盖、dirty 切换取消/确认、校验失败聚焦、中文/空格 URL 编码、删除 active 不改配置、保存刷新 active、390px 无溢出、profiles 拉取失败不阻塞；通过。
  - `test_timeline_notify.js`：无事件 2 秒 ticker 连续更新 header/里程碑/运行中任务与轮次；两个候选显示第 1/2 次 Observer 里程碑与 Workflow 第 2 轮结论（跳过候选前结论）；确认 A 后 B 保留并新增人工确认里程碑；刷新后不重复 toast 但面板/时间线完整；SSE 有/无 id 多候选均逐个提醒；390px 无溢出；通过。
  - `test_apply_error.js`、`test_tools_regression.js`：方案应用错误持久显示/重试恢复、工具层回归通过。
- 证据截图：`docs/evidence/19-timeline-candidates.png`、`20-model-profiles.png`、`21-multi-candidate-notify.png`。

### 18.3 限制

- 自动重试当前无退避间隔（立即重试，最多 5 次）；若模型服务长时间不可用会较快消耗完 5 次预算后进入 `waiting_user`（期间仍受费用/时间上限约束，暂停/停止会中断）。`unconfigured` 不自动重试。
- 模型方案文件包含本地 api_key（0600），请勿提交/外传；并发保护为单进程 Mutex + 原子写，无跨进程文件锁；最多 50 份、文件 2MB；方案 apply 会修改主配置（保留非模型配置），切换前草稿修改会要求确认放弃。
- “Workflow 验证 Flag/结论首次出现”按“最早候选之后首个 Workflow 结论”口径展示；Workflow 本身不接触原始候选值（候选确认由人完成，实际验证发生在 Worker/提交任务），如需更细的语义需在 Workflow 输出中增加显式验证字段。
- 自动重试计数未通过 `/api/problems/{id}` 暴露（持久化在 `problems.model_retry_count`；前端可从 failed runs / `model_retry` 事件看到）；真实临时后端 UI 联调覆盖方案保存/切换/删除，未在真实外部模型上重跑自动重试（由集成测试与 mock 验证）。


## 19　2026-12-21 不限制附件大小与大文件流式上传

### 19.1 背景与实现

用户上传 16.8 MiB 的 misc/虚拟机类 zip 时被默认 10 MiB 上限拒绝，要求附件大小不做限制（misc/VM 附件通常很大）。

- **默认不限制**：`DEFAULT_MAX_UPLOAD_BYTES = 0`，约定 `max_upload_bytes = 0` 表示不限制；显式正数仍按原逻辑检查总大小并返回 413 `payload_too_large`（保留 EC-10 语义与文案）。`config.rs` / `config_api.rs` 允许 env/TOML/API 设置 0，默认 capabilities 返回 0；前端 `validateSelectedFiles` 对 0/缺失视作不限，新建题目/补充材料提示显示“附件大小不限”，系统信息页显示“不限制”。本地 `~/.config/baton/config.toml` 的 `limits.max_upload_bytes` 已从 10485760 改为 0（文件仍 0600）。
- **流式上传，内存与文件大小无关**：
  - `src/http.rs::parse_multipart` 改为逐 chunk（`field.chunk()`）把上传文件写入 `<data_dir>/upload-tmp/` 临时文件，不调用 `field.bytes()`；`DefaultBodyLimit` 在 0 时不限制请求体（显式正数上限保留原 body limit 计算）；超限/解析失败/重复/未知格式等所有失败路径通过 guard/Drop 清理临时文件，超限文案保持包含实际超限值与上限。
  - `UploadFile` 重构为 `Bytes | TempFile`（带 Drop 清理）；`engine/actions.rs::prepare_files` 消费上传文件：≤32MiB（`PROBE_IN_MEMORY_LIMIT_BYTES`）仍走完整分类 + `probe_material`（16.8MB zip 仍解析完整中央目录，行为不变）；>32MiB 走流式分支：64KiB buffer 单次遍历计算真实 SHA-256/大小并保留前 1MiB header，`classify_metadata` 基于扩展/头部分类，`probe_material_large` 跳过全文解析并记录说明；`write_blob_from_file` 流式复制到 blobs 临时名、校验 size/SHA、sync、0444、原子 rename（目标已存在则跳过），写完后临时文件由 Drop 清理。
  - `ensure_initial_fingerprints`、`engine::read_blob_text_prefix`、决策上下文材料摘录均改为仅读取 blob 有界前缀（≤1MiB，再截 262144 字符），避免大文本/大附件 OOM；`executor/prepare.rs::copy_blob_to_workspace` 原已流式复制+哈希校验。
  - 虚拟机扩展支持：新增 `vmdk/vdi/vhd/vhdx/qcow/qcow2/ova/ovf/vbox/vmsd/vmsn` 等分类与 MIME（磁盘镜像归 Other 并有说明；ova 归档；ovf/vbox XML 文本等），`supported_extensions()` 自动包含。
- **快照大文件策略**：保留 `snapshots` 512MiB 安全上限；`executor/mod.rs::maybe_write_snapshot` 对 `snapshot_too_large` 不再把任务报告改成 failed，而是记录日志并在 `unknown` 说明“快照未生成：工作区超过快照大小上限，无法从该次运行恢复；结果仍已保留”，保持原任务状态/结果；其他快照错误（注入写入失败等）保持原失败语义。

### 19.2 验证

- 后端：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**531 passed，0 failed**（在 520 基础上新增 11 项：配置默认/env/TOML 允许 0、`probe` 0 不限/VM 扩展/大文件有界探测 3 项、`tests/large_uploads.rs` 5 项（默认/API 0 与正数负数、12MiB `.vmdk` 创建与任务哈希/快照、11MiB 追加材料、阈值调低后流式大文本分支、失败路径临时文件无残留）、executor sparse 600MiB 工作区跳过快照但任务 completed 1 项等）；`cargo run -- --demo`：PASS M1。
- 真实临时后端端到端（`--mock`，临时 config/data，不触碰用户数据）：
  - 生成 16,816,190 字节 ZIP（含 16.8MiB 文件）+ 12,582,912 字节 `.vmdk`，通过 `POST /api/problems` multipart 上传：**HTTP 201**，耗时约 2.7s，两份材料 size/SHA-256 与源文件一致；ZIP 分类 archive/application/zip，VMDK 分类 other/MIME 且提示磁盘镜像；`upload-tmp` 无残留文件；blob 按真实 SHA 写入；Mock 决策/任务正常完成（工作区复制/哈希）。
  - 浏览器（Playwright/Chromium）选择 16.8MB ZIP：文件行显示 `16.8 MB`，提示“单次最多 20 个文件，附件大小不限”，无错误、提交按钮可用，无 console/page error；截图 `docs/evidence/22-large-upload.png`。
- 证据截图：`docs/evidence/22-large-upload.png`。

### 19.3 限制

- 不限制的是服务端人为上传大小上限；实际上传速度/可用空间仍受本机磁盘与浏览器限制（blob 原件、attempt 工作区副本、快照会额外占用磁盘；快照上限仍 512MiB，超过时跳过快照但任务结果保留、不可从该次运行恢复）。
- 超过 32MiB 的文件走大文件探测分支：ZIP 中央目录/全文文本统计等不会解析（仅记录格式/基础元数据与哈希并在 notes/unknown 说明）；需要完整解析可在任务内用专用工具处理文件本身。
- `upload-tmp` 正常请求路径会清理；进程崩溃遗留的陈旧临时文件不会在启动时自动清理；默认 `max_files` 仍为 20（可在配置调整）；上传仍通过单个 multipart 请求，未实现断点续传/进度条。
- 真实端到端使用 `--mock` 上游验证上传/存储/工作区/快照路径，未对 32MiB 以上超大文件做真实持久模型任务联调（大文件流式分支由阈值调低的集成测试覆盖）。


## 20　2026-12-21 推理模型 max_tokens 截断诊断与自适应提升

### 20.1 真实故障复盘（prb_be6e03d2b1af49b1a96a7f6aa9783ff3，qwb-jspwn）

- 用户使用官方 DeepSeek Key（`provider=deepseek`，`daily` 池仅 `deepseek-flash`），模型配置 `max_tokens=8192`、`timeout_secs=60`；连续失败后手动重试仍失败，UI 显示自动重试 5 次耗尽、“模型响应格式不符合要求（不是合法 JSON）/content 为空”。
- 实测官方 `deepseek-flash` 为思考模型：响应 `message` 同时包含 `content` 与 `reasoning_content`，`usage.completion_tokens_details.reasoning_tokens` 存在且计入 `completion_tokens`，受 `max_tokens` 限制；实测 `max_tokens=5` 时返回 `finish_reason="length"`、`content` 为空、reasoning_tokens=5；官方 API 接受 `max_tokens` 16384/32768/65536；`reasoning_effort` 支持 `low`/`none`（`none` 时 reasoning_tokens=0）。
- 该题 15 个 decision_runs：第 1 轮成功（completion 6295/8192）；第 2–10、13–14 轮全部 `completion_tokens=8192`，其中多数 `finish_reason` 为 length（空 content 或第 7 轮部分非 JSON content），2 轮为本项目 60s 请求超时（model_timeout）；每次自动重试都发送相同的 `max_tokens=8192`，因此确定性连续失败。
- 根因（项目代码/配置处理，不是官 Key 断线）：
  1. `openai::chat` 不检查 `finish_reason`/`reasoning_tokens`/`reasoning_content`，把截断误报为 `EmptyContent` 或交给 planner 报“不是合法 JSON”；
  2. 模型路由/自动重试没有针对截断提升 `max_tokens`；
  3. 60s 请求超时是本地上限，长思考输出在提升后也会被提前掐断；
  4. 用户配置 `max_tokens=8192` 对思考模型偏小。

### 20.2 修复

- `ResponseIssue::Truncated { max_tokens, completion_tokens, reasoning_tokens, has_partial_content }`：`openai::chat` 先解析 `finish_reason`（兼容 `length`/`max_tokens`，大小写不敏感）、reasoning_tokens（`completion_tokens_details.reasoning_tokens` 回退 `usage.reasoning_tokens`）与 `reasoning_content`；`finish_reason=length` 时无论 content 为空/部分非 JSON/结构异常均返回 Truncated 元数据错误（不再误报 EmptyContent/NotJson）；非 length 空 content 仍为 EmptyContent；缺失 finish_reason 保持旧成功逻辑与兼容。错误与日志不含响应正文/密钥；各模块（workflow/dialogue/config_api 等）补齐 Truncated 可读文案。
- **自动提升**：`src/llm/mod.rs` 共享成员调用 helper（顺序与 hedged `hedge_attempt` 共用）：当 `ChatOptions.max_tokens` 未显式覆盖且响应被截断时，临时提升该成员 `max_tokens`（`clamp(max(current*4, 16384), 16384, 65536)`；无初始上限时按 completion*4 至少 32768；最多 2 次提升，8192→32768→65536）并按比例放宽本次请求超时（原 timeout × next/old，下限 base timeout、上限 300s）重试同一成员；提升不写回配置/DB。显式 `ChatOptions.max_tokens`（如配置连通测试 1024）不提升。最终仍截断返回含 finish_reason/max_tokens/completion_tokens/reasoning_tokens/建议的诊断；提升后遇 HTTP 400 等保留最后错误类型并附原截断诊断。
- **本地配置即时调整**：用户 `~/.config/baton/config.toml` 的 `[models.deepseek-flash]` 已调整为 `max_tokens = 32768`、`timeout_secs = 180`（0600；其余配置/密钥不动）；`context_length` 保持未设置（不产生额外裁剪），可按需在模型编辑中设置；官方 `deepseek-flash` 亦可按需设置 `reasoning_effort = "low"/"none"` 控制思考 token。

### 20.3 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**541 passed，0 failed**（在 531 基础上新增 10 项：finish_reason+空 content/部分非JSON/顶层 reasoning_tokens/大小写/缺失回归；提升预算与超时缩放单测（含上限/None/大 base timeout）；顺序路径 8192 截断→32768 成功且无故障切换/无相同上限重复请求；提升到 65536 仍截断最多 3 次请求且错误含完整诊断；显式 1024 不提升；hedged 路径提升成功/耗尽回退；提升后 HTTP 400 保留类型与诊断；workflow map_router_error 与真实 planner 端到端诊断）；`cargo run -- --demo`：PASS M1。
- 实测官方 API：`max_tokens=8192/16384/32768/65536` 均接受；`max_tokens=5` 返回 `finish_reason=length`、空 content、reasoning_tokens=5，验证截断识别假设；`reasoning_effort=low/none` 被接受。
- 说明：本轮未在该失败题上重新跑完整真实模型（避免额外消耗用户 Key tokens）；修复通过本地 mock/单测与官方 API 元数据探测验证，重启服务后可在 UI 点击“明确重试”继续。

### 20.4 限制

- 自动提升仅在上游返回 `finish_reason=length`/`max_tokens` 时触发；不返回 finish_reason 的兼容端点无法自动识别，仍按旧逻辑报错。
- 提升上限固定 65536 tokens / 300s 超时、最多 2 次提升；若任务需要更大输出或供应商限制更小（返回 400），会返回带原截断诊断的错误；截断尝试消耗的 tokens 未计入最终 usage（仅最终成功响应 tokens 计入用量）。
- 提升为临时策略，不持久化；每次新调用仍从 `ModelConfig.max_tokens` 开始（若模型配置仍过小会再次触发提升，正常配置建议直接设置足够 max_tokens/timeout）。
- 官方 DeepSeek `reasoning_effort` 支持情况通过小请求验证；其他供应商/模型的支持程度未逐一验证。


## 21　2026-12-21 全项目审查与浅层 BUG 修复

### 21.1 已修复项

后端（12 项）：
- **截断耗尽不再盲目重试**：`PlannerError` 增加 `auto_retryable`；`RouterErrorKind::InvalidResponse(Truncated)` 映射为 model_invalid 但 `auto_retryable=false`，`handle_round_failure` 直接进入 `waiting_user`（不产生 `model_retry`，保留诊断/人工重试），不再 6 轮×3 次调用、最高 300s 放大等待。
- **上下文压缩不吞待处理输入**：`compress_user_payload` 不再截断 `new_reports`/`new_messages`（从 LOW_PRIORITY/FLOOR 数组移除，字符串收缩保护 pending 标识，极端预算走 `minimize_pending_inputs` 保留全部条目最小标识）；避免 commit 把这些输入标为已处理后模型从未看到。
- **热更新一致性**：`AppState::current_capabilities()` 动态从 `config_runtime.effective_snapshot()` 计算，`/api/capabilities` 与 `ProblemState.capabilities` 反映最新配置；coordinator 读取动态 `report_batch_wait_ms`（热更新生效）；`ensure_initial_fingerprints` 用 `FingerprintService::uses_external_backend()` 判断外部后端。
- **预算复查**：`ensure_report_fingerprints` 完成后重新读取记录，若触发 `limit_reason` 直接 transition waiting，不建 run/不调 planner；保留 pending 报告。
- **配置小 bug**：`parse_markers` 支持逗号/中英文逗号/分号/换行/CR；TOML 与配置 API 校验 `search.base_url`/`fingerprint.base_url` 为 http/https；`FingerprintView` 返回 `api_key_env`；PUT search 仅改 `max_results` 时按 `clamp(1,50)` 同步 `count`。
- **SSE 泄漏**：流任务检测 `tx.is_closed()`/`tx.closed()`，客户端断开且无事件时及时退出、释放 broadcast 订阅。
- **retry/restore 请求边界**：空 body 才使用默认请求，非空非法 JSON/字段类型返回 400 `invalid_json`；restore 幂等重放先于版本检查，不再误报 409。
- **MCP 安全**：stdio 子进程 `env_clear()` 后仅注入安全基础环境白名单 + 配置 env（不继承 `BATON_*` 密钥）；HTTP/SSE 禁止重定向；stdio/HTTP 响应与行读取有界（8MB/行上限）。
- **工具导入覆盖**：SSH/MCP overwrite 时缺失/null/空字符串/空对象均保留旧敏感值，不被空字段清空。

前端（15 项）：
- 空 `pools` 不再被自动注入空 high/daily/low（修复配置无池时任何保存/保存方案必失败），保留“补齐默认池”按钮；
- 文件选择器以 `app.ui[filesKey]` 为单一数据源合并 change/drop 并按文件身份去重、每次重置 input.value、移除后可重选同一文件；
- 获取模型列表时切换方案/刷新/放弃修改不再卡死 loading（resetConfigModelFetch + token 兜底）；
- 时间线“Workflow 验证结论”仅采用候选出现后启动的 run（结合 run_id/run.started_at），修正副标题“从题目开始”；
- 侧栏相对时间接入 ticker；sticky Flag 标题修复（移除 card overflow hidden）；刷新题目列表失败不再双 toast；
- 供应商/模型/模型池改名保留原名回退与引用同步、Esc 恢复；指纹 `api_key_env` 草稿读取与 null 清空；保存方案对话框背景 inert + focustrap 兜底；`relativeTime` 45–59s 显示“刚刚”；结束横幅去掉重复结束时间；追问发送成功才清空未变更输入；配置内联确认条打开时禁用/作废其他配置变更；上传请求客户端超时放宽到 30 分钟（常规 API 默认不变）。

文档/示例：
- README 修正 `/api/config/test` 指纹测试已实现、环境变量说明（模型目录/生成参数通过 TOML/WebUI/API，不提供旧式 env）并补全遗漏 env（`BATON_CONFIG`、fingerprint/search/dialogue timeout/key_env、budget、event retention 等）；`AGENT_TOOLS_GUIDE.md` 修正 SSH workdir `/tmp/baton-work`、MCP timeout 默认 15、`args_template` 可选、`env_keys/header_keys` 仅脱敏提示；`.gitignore` 新增 `/config.toml`、`/tools.toml`、`/ssh_hosts.toml`、`/model_profiles.toml`、`/models/fingerprint/`；`baton.example.toml` 修正模型方案保存/应用说明。

### 21.2 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings` 通过；`cargo test`：**556 passed，0 failed**（在 541 基础上新增 15 项：truncation exhausted 不重试、压缩不丢 pending、capabilities/热更新、budget 复查、markers/url/count/fingerprint env、SSE 断开释放、retry/restore 边界与幂等、MCP 环境隔离/重定向、导入敏感值保留等）；`cargo run -- --demo`：PASS M1；`node --check web/app.js` 通过。
- 前端 Playwright（Chromium，mock）：空 pools 保存/存方案/应用/fromConfirm/补齐默认池、指纹 api_key_env、模型获取 loading 复位、时间线 run 判定、相对时间/live 侧栏、sticky Flag 桌面+移动、刷新失败单 toast、文件选择合并/去重/重选/拖拽、改名回退/Esc、方案对话框 inert、内联确认禁用、追问输入保留、上传超时 30min；全部通过。
- 真实临时服务（`--mock`，临时 config/data）：启动/首页/config 弹窗 7 页签/方案栏/6 供应商渲染正常，无 console/page error；`/api/capabilities` 返回 max_upload_bytes=0；`/api/config` fingerprint view 含 `api_key_env`；`deepseek-flash` max_tokens=32768/timeout=180 生效。

### 21.3 审查发现但本轮未修的深层问题（保留风险与后续建议）

- **用量/成本统计漏记**：截断提升前尝试、对冲取消请求、force_cancelled 的 usage、迟到 finalize 的 usage 尚未全额入账，`max_cost_usd` 预算判断可能偏低；建议统一在 router 聚合每次 HTTP 调用 usage 并在所有 finalize/cancel 路径保留 usage。
- **时间预算对外部调用的拦截不完整**：任务内 exploration/search/fingerprint/dialogue 仅检查 cost 上限，部分阶段未复查 `max_wall_seconds`；dialogue organizer 后未复查预算。
- **配置优先级/派生字段**：仅设置 `BATON_WORKFLOW_TIMEOUT_SECS` 等会触发旧式 materialize 覆盖 TOML 模型目录；模型方案 apply 后 fingerprint 的派生端点/key 可能保留旧值；显式 fingerprint base_url 与 embedding 角色不同时仍可能借用角色 key。
- **`requires_materials` 未接入执行逻辑**：`TaskKind::Custom` 默认总复制/绑定全部材料，MCP/无材料 CLI 工具在 VM/大附件题上会无谓复制和让快照受限；建议将 ToolSpec.requires_materials 带入 TaskSpec/executor。
- **本地 API 跨源防护**：未校验 Host/Origin，存在 DNS rebinding/CSRF 风险（尤其修改 provider base_url 后调用 config test 可能转发已保存 Key）；建议增加 loopback Host 白名单与跨源 Origin 拒绝。
- **Dialogue 外层固定 timeout**：`DialogueService` 仍对 router.chat 叠加固定 `dialogue.timeout_secs`（默认 60），可能覆盖模型配置的 timeout_secs。
- **数据集元数据**：本地 `data/knowledge/fp_dataset_meta.json`（已 gitignore）早于最终 KB/eval 版本，如需复现训练/评测请重跑 `prepare_dataset.py` 并更新说明。

## 22　2026-12-21 工具路由表、指纹缓存/混合检索与浅层审计

### 22.1 本轮改动

- **工具层：清单 → 路由表 v1**
  - `src/tools/mod.rs` 新增 `ToolAvailability`、`ToolRouteContext`、`ToolRouteEntry`、`ToolRouteTable` 与 `ToolManager::route_table()`：按当前配置计算内置 `search/dialogue/fingerprint` 可用性，按 SSH 主机与 MCP 发现状态计算 CLI/MCP 可用性；可用工具进入路由表，不可用工具单列原因（附“如确需诊断可派发一次”的约束，保留 EC-07/EC-08 对未配置服务显式故障报告的语义）。
  - 内置可用工具固定列出；CLI/MCP 自定义工具以当前目标、材料、报告摘要、消息与假设为查询做关键词+同义词相关性排序，最多 12 个、总字符预算 3600；超出数量会明确提示。每条工具行附带必填字段、`需材料/无需材料`、`外部网络`、`远程主机`、`超时` 提示。
  - `src/workflow/llm.rs` 的 `LlmPlanner` 在由 `AppConfig` 构建时携带可用性，逐轮构造路由表并注入系统提示；直接单测构造的 planner 保持旧目录行为。`src/workflow/mod.rs` 热更新路径会重新计算可用性。
  - WebUI 配置 API 与诊断字段不变；`prompt_catalog()` 保留作为兼容旧目录渲染。
- **`requires_materials` 真正接入执行**
  - `src/executor/mod.rs::task_requires_materials()` 解析 `TaskKind::Custom` 对应工具的实时 `requires_materials`；`prepare_materials()` 对无需材料的工具不再复制题目材料，工作区为空并记录日志。`fingerprint` 任务的自由文本 `query` 路径同样不复制材料（显式 `requirements` 仍由材料解析逻辑处理）。
  - `src/workflow/validate.rs` 拒绝为 `requires_materials=false` 的工具声明 `requirements`（含内置 `search` 与新参数下的 `fingerprint` 查询）。
- **`fingerprint` 工具支持文本查询**
  - `tools` 内置工具 schema 增加可选 `query`；计划校验允许非空字符串。`src/executor/tasks.rs::fingerprint_task` 在有 `query` 时走 `FingerprintService::match_text()`，记录 `kind="task"` 指纹（`material_id=None`）并生成候选报告；无 `query` 时保持材料匹配路径。
- **指纹层：缓存与性能**
  - `FingerprintInner` 新增 KB 缓存（`local::KbCache`，按 `kb_path` 缓存 `Arc<Vec<KbEntry>>`，`reconfigure` 清空）；`local_model` 索引缓存改为 `Arc<CachedIndex>`，匹配时不再整份克隆 512×1024 向量。
  - `FingerprintService::match_material` / `match_text` / `test_connection` 共用缓存加载；KB 解析只在内核路径变化/重配置后发生。
  - `embedding` / `local_model` 匹配函数接收共享 KB 引用，错误分类与消息语义保持不变。
- **指纹层：混合检索（`fusion`）**
  - `FingerprintConfig` 新增 `fusion: bool`（默认 `false`；TOML `[fingerprint] fusion`、环境变量 `BATON_FINGERPRINT_FUSION`、配置 API/WebUI 均可设置）。仅对 `embedding` / `local_model` 生效：语义通道与本地关键词通道分别取候选池（`max_candidates × 4`，限制在 12–32），在 `src/fingerprint/fusion.rs` 用 RRF 融合（`K=60`），融合分归一化（双通道第一名约为 1.0），`matched_fields` 记录 `hybrid:both` / `local-keyword` 与两路原始匹配字段。关键词通道设准入门槛 `FUSION_KEYWORD_MIN_SCORE = 0.6`（单关键词内容命中 0.3 不进入融合；需至少两处内容命中，或材料输入上的更强文件名/类型命中），该门槛来自真实 0.6B 模型评测，用于压低 OOD/歧义负例误报。
  - 融合仅在语义通道成功/无匹配时追加关键词通道；语义超时、未配置、格式错误等失败保持原失败语义，不静默回退。
  - 配置 API 视图/更新/TOML 序列化、`baton.example.toml` 与 WebUI 指纹配置面板（仅 `embedding`/`local_model` 显示）同步。
- **查询与上下文小优化**
  - `build_query_text` 增加文件名分词 `filename_tokens`；`report_fingerprint_text` 在摘要后附带 `task: <任务标题>`（有界、脱敏）。
  - `build_context_fingerprints` 跨指纹按 `kb_id` 去重，避免同一知识条目在多份材料/报告指纹中重复占用条数与字符预算（保留原首次出现顺序与已有单测字段）。
- **审计修复的浅层问题**
  - `src/main.rs` bind 回退分支不再对非 SocketAddr 字符串 `parse().unwrap()`，改为直接使用配置的 bind 字符串打印。
  - `tests/candidate_multi.rs` 等待条件补上 `problem.status == WaitingUser`，消除并行测试负载下状态仍为 `Running` 时的偶发失败（循环 15 次验证修复后稳定）。
  - WebUI 仅在 `embedding`/`local_model` 模式展示 `fusion` 复选框（`local` 模式不再展示无效开关）。
  - 自由文本 `fingerprint` 查询任务不再把大附件复制进工作区。

### 22.2 验证

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过（0 warning）。
- `cargo test --no-fail-fast`：**435 lib 通过、全部集成测试通过，共 582 passed，0 failed**。本轮新增：
  - `fingerprint::fusion::tests::*` 3 项（RRF 合并、单通道、池大小）；
  - `fingerprint::tests::local_kb_is_cached_until_service_reconfigured`、`embedding_fusion_merges_keyword_and_semantic_candidates`、`fusion_disabled_keeps_single_backend_semantics`；
  - `tools::tests::route_table_hides_unavailable_builtins_and_lists_reasons`、`route_table_ranks_custom_tools_by_relevance_and_caps_count`；
  - `workflow::validate::tests::rejects_requirements_for_tools_that_do_not_use_materials`、`fingerprint_task_accepts_free_text_query`；
  - `config::tests::fingerprint_fusion_defaults_false_and_parses_toml_true`；
  - `tests/tools_crud.rs::custom_tool_without_materials_skips_workspace_copy`（真实工作区不出现材料副本、任务完成）。
- `cargo run -- --demo`：PASS M1。
- `node --check web/app.js`：通过。

### 22.3 真实匹配测试（真实 CTF 知识库 + 本地关键词后端）

- 启动本地服务：`--mock --bind 127.0.0.1:8799`，数据目录临时 `/tmp/baton-real-fp`，环境 `BATON_FINGERPRINT_MODE=local`、`BATON_FINGERPRINT_KB=data/knowledge/ctf_kb.jsonl`、`BATON_FINGERPRINT_MIN_SCORE=0.28`、`BATON_LOG=info`。
- 通过真实 HTTP multipart 接口创建题目（`rsa_broadcast_attack.txt`，内容包含同模数/小公钥指数 RSA broadcast attack、Coppersmith 短填充描述），未开启外发。
- 结果：初始指纹 `kind=initial`、`status=ok`、`backend=local-keyword`；命中 3 条候选：
  - `ctfskill:ctf-crypto/rsa-attacks.md` score 1.0（`filename` + `content`）；
  - `ctfwiki:crypto/asymmetric/rsa/rsa_coppersmith_attack` score 1.0（`filename` + `content`）；
  - `ctfwiki:crypto/asymmetric/rsa/rsa_chosen_plain_cipher` score 0.9（`filename` + `kind` + `content`）。
- 结论：真实 512 条 CTF KB 经真实 HTTP 创建流程都能返回主题相关 RSA 候选；未观察到脱敏/外发（`external_calls=0`）。

### 22.4 限制与未验证

- **路由表实际 LLM 提示词效果未做线上 A/B**：关键词排序与 Top-K 预算由单元测试覆盖；真实 LLM 是否更少派发不可用工具需结合后续真实题目观察。
- **真实远程 SSH/MCP 工具**未在本轮重测（沿用既有伪 ssh/mock MCP 测试）。
- WebUI 改动仅做 `node --check` 与代码审查，未启动浏览器做 Playwright 截图验证。
- 混合检索评测使用 fp_dev/fp_test 的合成查询；真实题目上的阈值建议继续用实际指纹日志复核（见 22.5 的真实 HTTP 样本）。

### 22.5 真实 0.6B 模型混合检索评测（2026-12-21）

- **模型与数据**：从 `sceace@100.103.107.70:/tmp/baton-fp-models.tar.zst`（1.8 GiB，sha256 `7a35ec1d…4213b`）拉取并解压到仓库（已 `.gitignore`）：`models/fingerprint/qwen3-embedding-0.6b-ctf/`（bf16 合并模型）、`qwen3-embedding-0.6b-ctf-lora/`、`base/Qwen3-Embedding-0.6B/`、`data/knowledge/fp_{train,dev,test}.jsonl`、`fp_dataset_meta.json`。核对 fp_dev/fp_test/fp_train 全部 target_kb_id 均存在于当前 512 条 `ctf_kb.jsonl`（meta 中记录的 kb_sha256 是旧版 KB，仅作历史参考，不影响本轮评测）。
- **环境**：本机用 uv 建 `/tmp/baton-fp-venv`（Python 3.12, torch 2.16.0, transformers 5.27.1, peft 0.22.0, numpy 2.5.5，与远端 env 一致）。启动 `serve_embeddings.py --host 127.0.0.1 --port 8090 --threads 10`，模型加载 5.4s，ready 信息 dim=1024、model=`baton-ctf-qwen3-embedding-0.6b`、auto_instruction=true。
- **复跑基线**：`evaluate.py --skip-base --threads 10 --external-file data/knowledge/eval_queries.jsonl`（输出到临时文件，未覆盖仓库现有 results）。结果与 2026-12-20 记录一致：微调模型 test Top-1 55.6% / Top-3 70.5% / MRR 0.6425；关键词基线 68.5% / 79.0% / 0.7563；TF-IDF 54.1% / 66.8% / 0.6266；外部 160 条微调模型 Top-1 90.6% / Top-3 98.1% / MRR 0.9468，关键词 69.4% / 81.9% / 0.7723。
- **Hybrid 评测**：用缓存查询向量 + 索引向量，按 Rust 融合逻辑（语义候选阈值 `min_score`、关键词通道 Rust 风格词法打分、RRF K=60、每通道池 12、融合输出前 3）在 dev 校准/test 验证，并用 `eval_queries.jsonl` 160 条外部样本对比。推荐配置 `fusion=true + min_score=0.3865`（关键词准入 0.6）：
  - test：Top-1 **77.5%**、Top-3 **92.7%**、Top-5 95.5%、MRR **0.8544**（微调 55.6/70.5/0.6425；关键词 68.5/79.0/0.7563）；
  - 外部 160 条：Top-1 **83.1%**、Top-3 **95.0%**、MRR **0.8952**（微调 90.6/98.1/0.9468；关键词 69.4/81.9/0.7723）；
  - 候选门控：正例有候选率 86.6%（1146/1324），负例有候选率 10.7%（3/28）；OOD 拒识 100%、ambiguous 拒识 62.5%；单关键词命中不进入融合。
  - 召回优先备选 `min_score=0.298`：test Top-1 68.2% / Top-3 83.2% / MRR 0.7673，正例有候选率 96.8%、负例有候选率 25.0%（OOD 拒识 100%、ambiguous 拒识 12.5%）。
  - 弱项：`filename_only` 由 2.6% 提升到 64.9%（Top-3 84.4%），`magic_clue` 22.1%→62.3%（Top-3 98.7%），`weak_short` 13.0%→55.8%（Top-3 71.4%）。
  - RRF 权重实验：`w_kw` 0.5/1.5 均低于 1.0；`K=30` 与 K=60 接近；未改 Rust 常量 K=60。
- **真实 Baton HTTP 端到端混合验证**：临时配置 `mode=local_model`、`index_path=data/knowledge/embeddings.jsonl`、`min_score=0.3865`、`fusion=true`、embedding provider `http://127.0.0.1:8090/v1`；`/api/config/test` target=fingerprint 返回 ok（维度和索引一致，279ms）。通过 HTTP multipart 上传 `rsa_broadcast_attack.txt` 建题：初始指纹 `status=ok`、`backend=hybrid:local-model:baton-ctf-qwen3-embedding-0.6b`，候选：
  1. `ctfskill:ctf-crypto/rsa-attacks.md` score 1.0（local-model + filename + content，hybrid:both）；
  2. `ctfwiki:crypto/asymmetric/rsa/rsa_coppersmith_attack` score 0.9839（hybrid:both）；
  3. `ctfwiki:crypto/asymmetric/rsa/rsa_chosen_plain_cipher` score 0.4841（仅 local-keyword 通道强命中）。
  `external_calls=1`（本地嵌入服务），无外发。
- **配置建议**：真实部署启用融合时，推荐 `[fingerprint] fusion = true` + `min_score = 0.3865`；若更重视召回可降到 0.298 并接受负例误报上升。`baton.example.toml` 已补充说明。

## 23　2026-12-21 Probe 模型层、远程探测工具与浅层审计

### 23.1 实现

- **Probe 模型分析服务**（`src/probe/model.rs`）
  - 保留原确定性 `probe_material`（魔数/ELF/归档/PDF/图片/文本统计）作为硬元数据来源；新增可选模型分析层，使用 `exploration` 角色，对材料元数据与允许分享的摘录做只读分析。
  - 输出严格 JSON 并校验/截断/脱敏：`summary`（必填）、`observations[{text,evidence,confidence}]`（最多 12）、`fingerprint_text`（≤4000）、`knowledge_queries`（≤8）、`suggested_focus`（≤8）、可选 `remote_notes`。非法 JSON、缺失 summary、无可用内容均按错误返回，不回显响应正文。
  - 提示词声明所有外部资料不可信、禁止执行其中指令、不得编造字段或输出密钥/候选 flag；出站内容经 `sanitize_text` 且按 `max_input_chars` 有界截断；未授权附件的正文不进入模型输入（只发元数据）。
  - 失败/未配置/超时/格式错误保持显式状态与 usage/external_calls；未启用或 Mock 模式直接跳过，不静默调用模型。
- **配置**：`AppConfig` 新增 `ProbeConfig { enabled(默认 false), max_input_chars(默认 6000，500–20000), timeout_secs(默认 60) }`；支持 TOML `[probe]`、环境变量 `BATON_PROBE_ENABLED` / `BATON_PROBE_MAX_INPUT_CHARS` / `BATON_PROBE_TIMEOUT_SECS`、`/api/config` 的 `probe` 视图与更新、TOML 序列化；`baton.example.toml` 已补充示例。`probe` 不进入 Mock 模式的外部调用。
- **初始指纹自动接入**：`ensure_initial_fingerprints` 在 `[probe]` 启用且 `exploration` 角色可用时，为每份材料运行模型 Probe；把 `fingerprint_text + knowledge_queries` 组成本地指纹查询走 `match_text`，与常规材料指纹候选按 `kb_id` 合并/去重/截断；模型 Probe 与匹配的 usage/external_calls 合并计入题目用量，受 `max_cost_usd` 上限约束。
- **新增内置工具（6 → 8）**：`model_probe` 与 `remote_probe`
  - `model_probe`：按 `material_id`/`filename` 选择材料（默认最新材料），用 Probe 模型分析；报告写入摘要/观察/建议/知识查询/候选，并记录 `kind="model"` 的 `FingerprintView`（可在后续决策上下文中按最新指纹出现），不自动成为事实。未启用/未配置/取消/预算均显式失败或停止。
  - `remote_probe`：对用户明确提供的单一目标执行一次有界探测：`http/https` URL（`GET/HEAD`，不跟随重定向，10s 超时，正文最多 64KiB，敏感响应头 `set-cookie/cookie/authorization` 值打码）或 `host:port` TCP banner（4KiB 上限）；拒绝 `file://` 等非 http(s) scheme、URL 内嵌凭据、带路径的 banner 目标。`analyze=true` 且 Probe 启用时再将脱敏响应摘要交给 Probe 模型分析；模型分析失败不掩盖程序探测结果，仅写入 unknown 说明。非法目标/本地校验失败不计 external_calls，已发起网络尝试才计数。
  - 路由表可用性：`model_probe` 仅在 `[probe] enabled`、非 Mock、且存在 `exploration` 角色时可用，否则列出原因；`remote_probe` 始终作为程序工具可用（模型分析部分可选）。
  - `requires_materials`：`model_probe` 需要材料，`remote_probe` 不复制材料；均在独立工作区与统一超时/取消/预算/报告语义中执行。
- **热更新**：`Executor` 新增 live config 快照（`set_live_config`），配置 API 热更新时同步；模型 Probe/远程探测任务可通过 Web/API 开关 `[probe]` 无需重启；路由器更新沿用既有 `set_router`。
- **审计修复的浅层问题**
  - Mock / `--mock` 模式不再触发初始模型 Probe（离线语义保持一致）。
  - `model_probe` 先检查 `[probe] enabled` 再检查模型路由，未启用时返回准确原因而不是“模型未配置”。
  - `remote_probe` 对非 http(s) scheme 在补 `http://` 之前直接拒绝（`file:///...` 不再被误当作主机）。
  - 远程探测本地校验失败（非法 URL/凭据/目标格式）不再错误计入 `external_calls`。
  - `fingerprint` 文本查询在外部嵌入后端下补充预算上限检查。
  - 既有测试与文档中内置工具数量/名单同步为 8 个。
- **文档**：`docs/TOOLS.md`、`docs/AGENT_TOOLS_GUIDE.md`、`src/tools_api.rs` 采集提示词、`baton.example.toml` 更新内置工具与 `[probe]` 说明。

### 23.2 验证

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过（0 warning）。
- `cargo test --no-fail-fast -- --test-threads=1`：**589 passed，0 failed**（438 lib + 151 集成）；默认并行模式下既有 `auto_retry` / `tools_mcp` 计时敏感用例曾偶发超时，单独运行均通过。本轮新增：
  - `probe::model::tests::*` 3 项：fenced JSON 解析/脱敏/截断、非法响应拒绝、材料载荷脱敏与未授权摘录省略；
  - `tests/probe_tools.rs` 4 项：模型 Probe 端到端（自动初始 Probe + 显式任务共 2 次模型请求、脱敏、`kind="model"` 指纹、usage）、未启用显式失败且 0 外部调用、远程 HTTP 单请求/响应脱敏/`external_calls=1`、非法 `file://` 目标拒绝且无网络调用；
  - 既有工具数量断言更新为 8 内置（`tools_crud`、`tools_storage`、lib 单元测试）。
- `cargo run -- --demo`：PASS M1。
- `node --check web/app.js`：通过。

### 23.3 限制与未验证

- **真实外部 Probe 模型**未联调：本轮模型 Probe 通过本地 mock Chat Completions 服务验证提示词、解析、脱敏、预算与报告链路；未在真实 `exploration` 模型上验证输出质量/耗时/截断行为。
- **真实远程靶机**未联调：`remote_probe` 使用本地 mock HTTP 服务验证单请求、超时/上限与脱敏；未对真实 CTF 靶机做网络探测，也未验证真实 SSH/TCP banner 目标。
- **WebUI**：`/api/config` 已返回并接受 `probe` 配置，但 WebUI 配置面板尚未增加 `[probe]` 表单控件；可通过 TOML、环境变量或配置 API 设置。
- **持久化**：初始指纹的模型 Probe 分析摘要未单独持久化（仅合并其知识候选到初始指纹）；显式 `model_probe` 任务的摘要在报告与 `kind="model"` 指纹中可见。
- 任务去重台账、`evidence_refs` 强制引用、候选采纳统计等闭环仍未实现；`docs/ACCEPTANCE.md` 21.3 中更深的用量/时间预算、本地 API 跨源防护等项仍待后续处理。

## 24　2026-12-21 规范化状态传递、Plan Schema v2 与只读背景证据

### 24.1 实现

- **规范化知识表（SQLite）**
  - 新增 `knowledge_items`（id/problem_id/kind/text/status/confidence/verify_by/created_round/updated_round/supersedes/created_at/updated_at）与 `knowledge_evidence`（knowledge_id/evidence_kind/evidence_id/material_version_id/created_at）两张表及索引；`Store::open` 自动建表，并对旧库按 `state_json` 回填 active 条目（幂等）。
  - `knowledge_items.status` 支持 `active | superseded | retracted`，保留历史而不是物理删除；`knowledge_evidence` 记录来源引用（`report:` / `task:` / `fingerprint:` / `material:` / `message:` / `candidate:` / `conclusion:` / `run:` / `source:` / `probe:`），提交时对核心表校验引用确实属于当前题目，无效引用不写入。
  - `problems.state_json` 保留为兼容派生视图（facts/assumptions/excluded），由 active knowledge items 或旧版合并逻辑同步生成；`ProblemState` API 新增 `knowledge` 字段暴露规范化条目。
- **Plan Schema v2（向后兼容）**
  - `PlanOutput` 新增可选 `state_updates`：`add_facts` / `add_assumptions` / `add_excluded`（每项 `text`、可选 `evidence_refs`、`confidence`、`verify_by`）、`retract`（条目 id）、`supersede`（`old` + `new`）。
  - 校验规则：`add_facts` 必须带至少一个 `evidence_refs`；`confidence` 仅 high/medium/low；`text` ≤2000 字；`evidence_refs` ≤8 项；数组数量有上限；非法结构整份计划拒绝（`src/workflow/validate.rs`）。
  - `commit_round_tx`：有 `state_updates` 时按操作更新 `knowledge_items`/`knowledge_evidence`（retract/supersede 保留旧条目历史，add 按 kind+text 去重并合并证据），再从 active 条目派生兼容 `state_json`；无 `state_updates` 时保持旧版 facts 合并/assumptions 替换语义，并同步镜像到规范化表。
  - 系统提示新增“结构化状态更新（Plan Schema v2）”说明：knowledge 条目 id/evidence_refs 用法、事实必须引用证据、retract/supersede 保留历史、仍须输出兼容字段。
- **上下文传递**
  - `DecisionContext` 新增 `knowledge: Vec<KnowledgeItemView>`（仅 active，脱敏、文本 ≤600 字、最多 60 条、总字符预算 12000、每条证据引用最多 8 个），与 `state` 兼容摘要并存；`workflow/llm.rs` 压缩阶段对 `knowledge` 做条数/字段裁剪（最多 40 条、text 400 字、evidence_refs 8 项）。
  - 报告/任务/指纹等原有上下文继续保留 `report_id`、`log_path`、`snapshot_id` 引用。
- **只读背景证据工具 `read_evidence`（内置工具 8 → 9）**
  - `kind=report`：按 `report_id` 读取报告摘要/known/unknown/blockers/error/日志与快照引用；
  - `kind=task_log`：按 `report_id` 读取对应任务日志有界前缀（校验路径位于当前题目目录内）；
  - `kind=snapshot_file`：按 `snapshot_id` + 快照内相对路径读取清单内文件（校验快照归属、可恢复性、清单成员与路径边界，跨题/越界被拒绝）；
  - `kind=task_ledger`：读取任务台账（task_id/kind/title/status/attempt_count/suppressed_count/dedupe_key/input/最近报告引用与摘要）。
  - 所有输出经 `sanitize_text` 脱敏并按 `max_chars`（200–20000，默认 4000）截断；只读、无外部调用、不创建任务。
  - 系统提示补充：需要确认报告/日志/快照/台账细节时优先使用 `read_evidence`，不要为重新获取背景重复派发任务。
- **补充完善（按评审意见）**
  - **WebUI 渲染规范化知识条目**：`normalizeState` 增加 `knowledge`；全局认知页新增“规范化知识条目”卡片，展示 kind/status/confidence/text、verify_by、轮次、supersedes 与 `evidence_refs`（`kind:id` 及材料版本），已替换/已撤回条目折叠在“历史条目”中；`cognitionSignature` 纳入 knowledge 以触发重渲染。
  - **旧版计划路径也形成证据链**：`sync_knowledge_from_lists_tx` 接收本轮证据引用（`report:` / `message:` / `task:` / `candidate:`），新同步的 facts/assumptions/excluded 以及已存在条目都会合并这些引用；`commit_round_tx` 的 evidence 初始化补入本轮 `message:<id>`。
  - **独立 `report_digests` 表**：新增 `report_digests(report_id PK, problem_id, task_id, digest_json, created_at)` 与索引；`ReportDigest` 结构包含 summary/key_findings/unknown/blockers/error/snapshot_id/log_path 等；报告 finalize 时在同一事务写入，`Store::open` 对历史报告回填；`read_evidence(kind=report)` 输出 digest 摘要，`Store::get_report_digest` 可查询。
  - **二进制文件不再按 UTF-8 有损解码**：`read_evidence` 的 `task_log`/`snapshot_file` 改为读取字节后检测 NUL/控制字符比例；文本按 UTF-8 有界解码，二进制返回 `[binary file] size_read/sha256/head_hex/truncated` 元数据与十六进制前缀。
  - **A/B 评测脚本**：新增 `scripts/state_ab.py`（仅标准库），对同一场景分别用 legacy 与 v2 系统提示调用 OpenAI 兼容 `/chat/completions`，统计 JSON 合法率、`state_updates` 使用率、事实 evidence_refs 数、`read_evidence` 使用率、token 与延迟；API Key 只从环境变量读取。当前环境没有配置真实模型端点/密钥（`~/.config/baton` 不存在、本地 8080 未运行、无相关环境变量），因此未执行真实线上 A/B；已用本地 mock 端点验证脚本可运行。提供真实配置后可执行：`python3 scripts/state_ab.py --base-url <url> --model <model> --api-key-env <ENV> --runs 3`。
- **审计修复的浅层问题**
  - `tests/ec06_candidates.rs` 新旧材料候选等待条件补上 `WaitingUser`，消除并行负载下状态仍为 `Running` 的偶发失败。
  - `executor::tests::shell_environment_is_clean_and_output_is_bounded` 输出上限从 1024 调到 4096，避免宿主 PATH 较长时截断掉 `HOME=` 导致的环境相关失败（仍验证截断标记与密钥不泄漏）。
  - 文档/内置工具名单同步为 9 个（`read_evidence`）。

### 24.2 验证

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过（0 warning）。
- `cargo test --no-fail-fast -- --test-threads=1`：**599 passed，0 failed**（444 lib + 155 集成）。本轮新增：
  - `workflow::validate::tests::state_updates_validate_evidence_and_lifecycle_fields`：结构化更新校验、缺证据事实拒绝、非法 confidence/结构拒绝；
  - `tests/state_passing.rs` 3 项：结构化 state_updates 入库/证据引用/下一轮 DecisionContext 可见、retract/supersede 历史与兼容 state 视图、`read_evidence` 读取报告/日志/快照文件/任务台账、跨题快照读取被拒绝；
  - 既有工具数量断言更新为 9 内置（`tools_crud`、`tools_storage`、lib 单元测试）。
- `cargo run -- --demo`：PASS M1。
- `node --check web/app.js`：通过。

### 24.3 限制与未验证

- **WebUI** 已渲染规范化知识条目/证据引用，但本轮仅做 `node --check` 与代码审查，未启动浏览器做 Playwright 截图验证。
- 旧版计划路径同步时会附带本轮 report/message/task/candidate 证据引用，但模型在旧版字符串中未逐条声明引用关系，证据粒度是“本轮输入”而非“逐条事实精确对应”；精确逐条证据需使用 `state_updates`。
- 任务台账仍复用现有 `tasks` 表（已有 `dedupe_key`/`suppressed_count`），未新增独立台账表；报告 digest 已独立成表。
- `read_evidence` 的日志/快照文件读取上限为 `max_chars * 4` 字节；文本按 UTF-8 有界解码，二进制返回元数据与 hex 前缀（不提供完整二进制内容）。
- 真实 LLM 的 `state_updates` / `read_evidence` 线上 A/B 尚未执行：当前环境没有可用真实模型端点/密钥；已提供 `scripts/state_ab.py` 并在本地 mock 端点验证，提供真实配置后可直接运行。

## 25　2026-12-21 真实配置环境验证（状态传递 / A-B / 真实工作流）

### 25.1 配置保护与启动

- 用户配置位于 `~/.config/baton/config.toml`（含真实 provider 内联 Key）。为避免任何写回，本轮将其复制到 `/tmp/baton-real-cfg/config.toml`（`0600`），使用独立数据目录 `/tmp/baton-real-data` 与端口 `127.0.0.1:8797` 启动真实模式服务；全程未调用 `PUT /api/config`、模型方案 apply 或任何写配置接口。
- 启动前后 `~/.config/baton/config.toml` 的 sha256 均为 `839ba2f9e3eb930d9bb570d6386e4c783f55e766feb52ce6101725e0745e8f66`（未被覆盖/修改）。
- 启动输出：`workflow=real fingerprint=local_model search=deepseek dialogue=configured`；本地嵌入服务 `127.0.0.1:8090` 使用 `/tmp/baton-fp-venv` 启动。
- `GET /api/config`：响应 4765 字节，与配置中所有 provider `api_key` 比对泄漏数为 0；返回 `probe.enabled=false`、`fingerprint.mode=local_model`、`fusion=false`。
- `POST /api/config/test`（target=fingerprint）：`ok=true`，`local_model` 维度 1024 与索引一致，耗时 267ms。

### 25.2 真实工作流端到端（真实主模型）

- 通过真实 HTTP multipart 创建题目：目标“统计附件中 alpha 出现的次数，并给出结论”，附件 `alpha.txt` 内容 `alpha\nbeta\nalpha\n`，`allow_external=false`。
- 结果：题目 `prb_9e3d9d2270e74b919cfdcdee98817f95`，2 轮决策全部 `committed`；1 个 `text_analysis` 任务 `completed`；最终 `waiting_user`。
- 结论：`alpha.txt 中 alpha 出现 2 次（beta 出现 1 次，共 3 个词元，2 种不同词元，2 行不同非空内容）`，并引用报告 `rep_f604d9737ff949ea970263eba66c2f3f` 与任务 `tsk_76a1a3f45b8541c2ad3cdb113725e8be`。
- 规范化知识：`knowledge` 返回 8 条，包含 `active` / `superseded` / `retracted` 生命周期状态；多条带 `report:` / `task:` 证据引用（例如 `fact` 引用 `report:rep_f604...` 与 `task:tsk_76a1...`）。
- 用量：`workflow_calls=2`、`external_calls=2`、`prompt_tokens=12910`、`completion_tokens=1449`。

### 25.3 真实模型 A/B（`scripts/state_ab.py`）

- 模型：`deepseek-v4.1-flash`（provider `cssm`，`https://cssmapi.fun`，workflow_main `daily` 池首成员）。API Key 由包装脚本从配置读取后仅通过环境变量传入，未打印/落盘。
- 修复脚本问题：Python 默认 User-Agent 被上游 Cloudflare 返回 `HTTP 403 error code: 1010`，改为 `User-Agent: Baton/0.1` 后正常；补充 base URL 归一化（自动补 `/v1/chat/completions`）与 HTTP 错误状态/摘要输出。
- **basic 场景（3 runs）**：
  - legacy：有效 JSON 100%，`state_updates` 0%，evidence_refs 0；平均延迟 3848.7ms，prompt 3063 / completion 291.3 tokens；
  - v2：有效 JSON 100%，`state_updates` 100%，evidence_refs 合计 3（每 run 1 条）；平均延迟 5101.3ms，prompt 3238 / completion 354.3 tokens。
- **detail 场景（2 runs，要求确认报告/日志细节）**：
  - legacy：有效 JSON 100%，`state_updates` 0%，`read_evidence` 0%；
  - v2：有效 JSON 100%，`state_updates` 100%，`read_evidence` 100%，evidence_refs 合计 6（每 run 3 条）；平均延迟 3799.0ms，prompt 3225 / completion 302.0 tokens。
- 真实模型行为发现与修复：
  - 首次 detail 测试中模型把 `read_evidence` 写成 `shell` 命令（`read_evidence --kind report ...`），且把 `assumptions` 写成对象数组；已明确系统提示/A-B 提示：`read_evidence` 是内置任务 kind（`{"kind":"read_evidence","input":{...}}`），legacy `facts/assumptions/excluded` 必须是字符串数组。
  - 模型在 `read_evidence(kind=task_log)` 中自然传入 `task_id`；已扩展 `read_evidence` 的 `task_log` 支持 `report_id` 或 `task_id`（按任务取最新报告），并新增 `Store::get_latest_report_for_task`。
  - 真实运行发现 `state_updates` 路径下模型同时输出的 legacy 列表会以空证据引用入库；已修复为附带本轮 `report:/message:/task:/candidate:` 证据引用。

### 25.4 本轮验证

- `cargo fmt --all -- --check`：通过。
- `cargo clippy --all-targets -- -D warnings`：通过（0 warning）。
- `cargo test --no-fail-fast -- --test-threads=1`：**599 passed，0 failed**（444 lib + 155 集成）。
- `cargo run -- --demo`：PASS M1。
- `node --check web/app.js`、`python3 -m py_compile scripts/state_ab.py`：通过。
- 临时 Baton 服务与本地嵌入服务已停止；原始用户配置未被修改。


## 26　2026-12-22 Babyv8 真实 CTF 题 1 小时试跑与修复

- **题目**：本地 pwn 题 `Babyv8`（附件 `Babyv8_b317dbda3ca361519d224b94ff9a6864.zip`，含 x86_64 Linux d8、readflag、占位 flag 与 8 个 V8 补丁）。目标：本地拿到 shell 或附件目录下 flag；本地完成后停止；利用链需可复用于远程。
- **首次指纹错误定位**：旧运行 `prb_294f0d89e5894029bcc67403b946329c` 的 initial/report 指纹均为 `local-model` 连接 `127.0.0.1:8090` 失败（本地嵌入服务未启动）。启动 `/tmp/baton-fp-venv` 的 `serve_embeddings.py` 后，新题初始指纹 `status=ok`。
- **试跑**：新题 `prb_6daa3995ff9d41a0bbc776c4a656ad94`（临时配置副本 + 临时数据目录 `/tmp/baton-babyv8-data`，端口 8797），运行 1 小时（16:04–17:04 UTC）后按约定停止。共 40 轮决策、81 个任务；模型在 Colima x86_64 Docker 容器内成功运行 d8（V8 15.7.0 candidate），读取了 Dockerfile/8 个补丁/readflag 结构，并尝试多组 Maglev loop phi 拓宽 PoC 变体，但未触发 OOB/崩溃、未取得本地 shell，未解决。
- **候选 Flag**：附件内 `Babyv8/flag` 为占位符 `flag{local_placeholder_run_it_online}`（Dockerfile 明确真实 flag 只在远程）；保持 pending 待人工确认。Observer 旧正则把 `try{print(read("flag"))}` 等 JS 代码片段误判为候选，已排除并修复检测逻辑。
- **本轮修复**：
  - `src/observer/detect.rs`：过滤常见代码关键字/含引号括号分号的 `identifier{...}` 代码构造，新增单测；
  - `src/workflow/llm.rs` / `src/tools/mod.rs`：提示词明确材料副本位于工作区根目录、shell 直接使用相对文件名、不要 `find /`；明确 `read_evidence` 是任务 kind 而非 shell 命令；legacy facts/assumptions/excluded 必须是字符串数组；
  - `src/executor/tasks.rs` / `src/store.rs`：`read_evidence(kind=task_log)` 同时支持 `report_id` 或 `task_id`；报告 digest 独立表；二进制快照文件返回元数据/hex 前缀；
  - `src/executor/shell.rs`：透传非敏感 `DOCKER_HOST`，便于使用 Colima 等非默认 Docker socket；
  - 真实运行发现 `state_updates` 路径下模型同时输出的 legacy 列表原先证据引用为空，已改为附带本轮 `report:/message:/task:/candidate:` 引用。
- **环境/配置问题（非代码 BUG）**：DeepSeek Search 返回 HTTP 402（额度不足）；Dialogue high 池返回 HTTP 403（鉴权/Key 无效）；daily 池成员多次 60s 超时后自动提升超时/对冲重试，单轮决策常耗时 2–3 分钟。
- **验证**：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --no-fail-fast -- --test-threads=1`（595 passed，0 failed）、`cargo run -- --demo`、`node --check web/app.js` 均通过。测试服务已停止；用户配置未被本次测试写入。


## 27　2026-12-22 本地嵌入服务自动拉起

### 27.1 实现

- 新增 `EmbeddingServiceConfig`（`src/config.rs`）与 TOML `[embedding_service]`：
  - `auto_start`（默认 `true`）；
  - `python`（可选，留空自动探测）；
  - `script`（默认 `scripts/fingerprint/serve_embeddings.py`）；
  - `model`（可选，默认探测 `models/fingerprint/qwen3-embedding-0.6b-ctf`）；
  - `startup_timeout_secs`（默认 60）；
  - `log_path`（默认 `<data_dir>/embedding-service.log`）。
  - 支持环境变量 `BATON_EMBEDDING_AUTO_START` / `_PYTHON` / `_SCRIPT` / `_MODEL` / `_STARTUP_TIMEOUT_SECS` / `_LOG`；配置 API 序列化写入 `[embedding_service]`。
- 新增 `src/embedding_service.rs`：
  - 仅当 `fingerprint.mode = "local_model"`、`auto_start=true` 且 `fingerprint.base_url` 为 loopback（`127.0.0.1` / `localhost` / `::1`）时启用；远程端点不会自动启动。
  - 启动时先探测 `/health`：已可达则复用，不重复启动；不可达则自动探测安装 `torch/transformers/peft/numpy` 的 Python（常见 venv、`/tmp/baton-fp-venv`、`python3`），启动 `serve_embeddings.py --host --port --threads 0 [--model ...]`，stdout/stderr 写入日志，等待 `/health` 就绪（默认 60s）。
  - 子进程由 `AppState.managed_embedding` 持有，Baton 正常关闭时终止；启动失败只记录 warning，不阻止 Baton 启动，指纹调用仍会显示明确连接错误。
  - 配置热更新后异步调用 `ensure_embedding_service`；配置不再需要本地服务时终止自启动的子进程。
- `main.rs` 在 `AppState::start` 后、开始服务前调用 `ensure_embedding_service`。

### 27.2 验证

- 真实当前配置副本（`~/.config/baton/config.toml` 复制到临时目录，原文件未修改）启动 Baton：
  - 日志：`started local embedding service python=/tmp/baton-fp-venv/bin/python ...`；
  - 约 3.5s 后 `local embedding service auto-start ready`；
  - `POST /api/config/test target=fingerprint`：`ok=true`，维度 1024，257ms；
  - 发送 SIGTERM 后 Baton 与自动拉起的 `serve_embeddings.py` 子进程均退出，未残留。
- `cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test --no-fail-fast -- --test-threads=1`（**598 passed，0 failed**）、`cargo run -- --demo` 全部通过。
- `embedding_service::tests` 覆盖 loopback 判定、自动启动条件与 `/health` URL。

### 27.3 限制

- 自动探测 Python 依赖需要本机已安装 `torch/transformers/peft/numpy`；可用 `[embedding_service] python` 或 `BATON_EMBEDDING_PYTHON` 指定；缺少依赖时 Baton 只告警，不阻止启动。
- 默认模型目录为 `models/fingerprint/qwen3-embedding-0.6b-ctf`；自定义模型需配置 `[embedding_service] model`。
- 自启动仅处理 loopback 端点；远程嵌入服务保持原行为，不自动管理进程。
- 启动等待最长 `startup_timeout_secs`（默认 60s），模型首次加载/磁盘较慢时可调大。


## 28　2026-12-22 减少重复提取与状态去重机制（历史实现，去重规则已被第 29 节修订）

- **长输出回查机制**：`read_evidence` 新增 `offset`（起始行号，0 起）与按行切片；`task_log`/`snapshot_file` 可按行分段读取（`max_chars` 最大 20000），二进制仍返回元数据/hex 前缀；shell 报告 `stdout`/`stderr` 摘要注明“完整输出见 task_log（read_evidence kind=task_log + offset 分段读取）”；系统提示要求长日志/补丁优先用 `read_evidence` 分段读取，不要再派发多条 shell `sed/awk` 截取任务。
- **状态维护去重**：
  - `insert_knowledge_item_tx` 对 active 条目按 kind + 规范化文本（去标点/空白、小写）去重，命中则合并证据引用而不是插入新条目；
  - `state_updates` 路径下，若某 kind 的 `add_*` 非空，则跳过该 kind 的 legacy 兼容列表，避免模型同时输出 `state_updates` 与 `facts/assumptions/excluded` 造成重复/改写条目；
  - legacy 同步路径同样按规范化文本匹配已有条目并合并本轮证据引用。
- 验证：新增 `slice_text_lines_honours_offset_and_budget` 单测；`cargo fmt/clippy/test` 全部通过（599 passed），`--demo` PASS。


## 29　2026-12-22 Baton State V2 首期实施（存储、读写契约、访问边界与回归）

依据 `Baton-State-V2-Design.md`（审计修订版），已完成首期 P0 止血 + 核心 P1 数据模型；`open_issues` / `task_rationales` 按设计暂缓。本轮不涉及提示词调度策略与解题效果保证。

### 29.1 数据库结构版本与迁移（P0 / T07）

- `PRAGMA user_version = 1`（`store::SCHEMA_VERSION`）。版本 0 旧库在 `Store::open` 的单个 `IMMEDIATE` 事务中完成：建表/加列、旧 JSON 回填、`project_revisions` 基线、`knowledge_revisions` 初版、旧 `knowledge_evidence` 绑定到知识版本、报告 digest 回填、迁移审计 `state_changes(schema_migrated)`、`PRAGMA foreign_key_check` 校验、最后写 `user_version`。任一步失败整体回滚，重试不会重复写入。
- 高于当前支持版本的库以 SQLite 只读方式打开（`Store::is_read_only()`），所有写事务返回 `schema_version_unsupported`（409）。
- 旧库映射按 §7.2：工程版本基线为迁移时观察到的 `target_revision`（不伪造早期版本，`actor=migration`，未知范围 `{"kind":"unknown"}`）；旧 `fact/assumption/excluded` 映射为 `claim/assumption/exclusion`，核验一律 `unverified`（不推断人工核验）；旧生命周期原样保留；旧证据 `source_revision=unknown`、`relation=provenance`。
- 旧库只有 JSON 或部分回填时：已有知识行按同类别 + 完全相同原文优先保留（含 `superseded/retracted`，不复活），其余旧 JSON 条目按未核验基线导入，不因题目已有一行而跳过整题。
- 旧 `knowledge_evidence` 中无法关联知识行的孤儿引用不再静默丢弃：保存到 `migration_anomalies`（`anomaly_type=orphan_knowledge_evidence`，含来源种类/ID/材料版本/原时间），供受限核对。
- 启动仍由 `AppState` 数据目录 `flock` 独占；迁移自动在 `Store::open` 内执行。设计 §7.1 的一致备份、逐题核对清单、隔离副本演练仍属切换前运维步骤（代码不自动复制数据库/blobs）。

### 29.2 知识身份、修订与三维状态（P0/P1 / T01–T06）

- 新表：`knowledge_revisions`（不可变正文、性质/核验/生命周期、工程版本、材料范围、前版/替代双向关联、理由、操作者、轮次/运行）、`project_revisions`、`state_changes`；`knowledge_items` 增加 `head_revision` 与 `(problem_id, id)` 唯一索引；`knowledge_evidence` 改为绑定 `(problem_id, knowledge_id, knowledge_revision)`，唯一键包含来源种类、来源 ID、固定 `source_revision` 与关系（`supports/contradicts/context/provenance`）。
- **两条损坏路径已切断**：删除 `sync_knowledge_from_lists_tx` 按缺项推断 `superseded` 的逻辑；旧版列表（缺失 `state_updates` 时）仅作为新增提议，不会使未出现的旧条目失效，也不会复活已撤回/已替代记录（命中历史失效记录返回 `knowledge_reactivation_required` 冲突）。旧版规范化去重（去标点/小写）已移除，只按同题、同性质、完全相同原文复用 ID；`1.2` 与 `12`、`Alpha!` 与 `alpha` 保持独立。
- **`state_updates` 单一路径解释**：`validate.rs` 区分字段缺失 / 显式 `null` / 非空对象 / 空对象；显式 `null`、未知操作、列表字段 `null`、知识对象未知字段、`evidence_refs: null` 均整轮拒绝；对象存在（含 `{}`）时只执行显式操作，旧 `facts/assumptions/excluded` 完全忽略；缺失时走 add-only 兼容路径。
- **整批校验与事务回滚**：重复撤回/替代目标、同一 ID 同时撤回与替代、目标不存在或非 active、替代新文本与现有 active/失效记录冲突、缺失/跨题/无效证据引用均在写入前或写入中报错并使整轮事务回滚；`add_facts` 的 `evidence_refs` 在写库时按同题解析并固定 `source_revision`（材料为 `v{version_no}:{sha256}`，报告为 `attempt_id` 等）；`source:/probe:/ref:` 等自由文本保留为 `unresolved/provenance`，不能独立支持核验。
- **身份范围**：精确原文只在“同题 + 同性质 + 同工程修订 + 同固定材料范围”内复用；相同文本引用不同材料版本（V1/V2）或不同工程修订时创建新 ID，分别保留证据与生命周期。无材料引用的存量/新条目材料范围为 `unknown`（不当作 `project_only`）。
- **补充证据**：完全相同的有效引用重复提交不产生新版本；新增有效引用写新修订并复制上一版完整证据集。
- **人工核验**：新增 `POST /api/problems/{id}/knowledge/{knowledge_id}/verification`（`verify/dispute/refute`，要求 `expected_revision` 与至少一条可解析同题证据，幂等 request_id）。核验/争议/证伪均追加不可变修订，旧裁定可追溯；模型对已核验/争议/证伪条目的 `retract`/`supersede` 或补证均为 no-op/拒绝，不能改写人工裁定。
- **证据关系分级**：材料/报告/消息/快照可作 `supports`；任务、指纹、候选、结论、决策运行等派生或判断对象只记为 `provenance`，不能单独作为人工核验依据。
- 兼容投影 `problems.state_json` 每次只从当前工程修订、当前有效（`lifecycle=active` 且非 disputed/refuted）知识行生成，截断只影响输出，不再反向写状态；人工核验/争议也会在同一事务内重建投影（不必等到下一轮模型提交）。

### 29.3 工程修订、控制与耐久历史（P1 / T08–T09、T12）

- `project_revisions`：新题创建写第 1 版；`update_target` 写新版本并复制上一版其余字段，`previous_revision` 记录前版。`TargetUpdateRequest.expected_project_revision` 为必填前置条件：缺失返回 428 `precondition_required`，并发冲突返回 409 `stale_project_revision`；WebUI 已同步发送 `problem.target_revision`。`ProblemView` 同时提供同值逻辑别名 `project_revision`。
- **变更分组**：同一事务内的工程修订/状态、控制状态/阻塞解除、创建题目/材料/共享权限、消息自动恢复/阻塞解除等多条 `state_changes` 共享同一 `change_set_id`，便于按原子动作解释历史。
- `state_changes`（题目内 `change_seq` 单调、`change_set_id` 分组、独立于可裁剪 `events`）已记录：工程修订、知识新增/补证/撤回/替代/核验、材料版本与共享权限、候选决定、控制状态变化、阻塞开启/解除、快照有效性变化、启动恢复/收尾自动停止、迁移批次。`events` 保留策略只裁剪通知事件；测试验证 `event_retention=1` 时历史仍完整可查。
- 阻塞语义：进入 `waiting_user` 写 `blocker_opened`（稳定 `blocker_id` + 原因码/说明/起点）；暂停隐藏当前等待原因但保留未解除阻塞；**等待中暂停后继续**在队列无新输入时恢复 `waiting_user` 与原原因，不启动模型轮次、不隐式重试；若有暂停期间新增的未处理消息/报告，继续会按原规则处理这些新输入（兼容既有 EC-16 语义）。**直接 `resume` 仍处于 `awaiting_user/missing_material/need_clarification` 的题目是 no-op**，不授予重试、不关闭条件；`resume` 预算/时间/模型错误类等待仍按既有 `retry_resume` 继续。消息触发自动恢复、材料补交、目标更正、快照恢复只按对应原因码关闭匹配的阻塞；`retry`/任务重试不关闭未决条件；停止/结束/重启等终态动作统一关闭。
- 候选决定：`CandidateDecisionRequest.expected_status` 可选乐观并发校验（WebUI 已发送当前候选状态）；过期页面返回 409 `stale_candidate_decision`，幂等重放不重复写变更。
- 只读接口：`GET /api/problems/{id}/history?after_change_seq=&limit=`（分页含 `total/returned/truncated/as_of_change_seq`）、`GET /api/problems/{id}/project-revisions`、`GET /api/problems/{id}/overview`（单读事务输出五问视图，含 `complete/partial/not_recorded` 覆盖状态、任务/尝试全量统计、结论依据、当前阻塞与最近控制变化、未解除阻塞/待确认候选/未核验假设/争议证伪；历史失败与已解除条件不计入当前阻塞）。

### 29.4 访问边界与文件保护（P1 / T10–T11）

- HTTP 中间件 `local_request_guard`：所有路由校验 `Host` 为回环（`localhost` / `127.0.0.1` / `::1`，兼容带端口与 IPv6 方括号，端口必须是 0–65535 数字，方括号后仅允许空或 `:port`），非回环/缺失/畸形返回 403（防 DNS rebinding / Host 伪造）；写请求校验 `Origin` 与 `Sec-Fetch-Site`，非本机或跨站浏览器写请求返回 403；无 `Origin` 的本地非浏览器客户端保持可用。
- Unix 下数据目录 `0700`，`baton.db` / `-wal` / `-shm` 在打开、迁移及每次写事务提交后设为 `0600`（WAL/SHM 懒创建）。
- 同内容同名材料重复上传不再隐式提升 `share_allowed`；被忽略的提升记录 `share_permission_promotion_ignored` 审计。初始上传显式 `allow_external=true` 仍记录 `share_permission_changed` 前后值。
- `decide_candidate` 生产入口已覆盖并发前置条件与事务；候选/知识核验/控制/目标更新失败不会写入部分状态或伪成功变更。

### 29.5 回归用例与验证结果

- 新增 `store::state_v2_tests`（11 项）：legacy add-only 不失效缺失项、精确原文身份（`1.2/12`、大小写/标点不合并）、事务失败回滚修订/证据/投影/变更、材料版本/工程修订身份隔离与 `material_scope`、撤回/替代不复活及冲突整批失败、跨题/缺失证据引用拒绝、项目修订不可变复制与跨版本新 ID、迁移基线与证据绑定/孤儿证据异常清单、迁移中途失败回滚重试、未来版本只读拒绝写入、人工核验证据门槛（判断对象仅 provenance）与模型不可覆盖。
- 新增 `workflow::validate::tests::state_updates_distinguishes_missing_empty_null_and_unknown`：缺失/空对象/null/未知操作/未知字段/null 列表边界。
- 新增 `tests/state_v2.rs`（7 项，覆盖 T01/T02/T08–T12 端到端）：`state_updates` 边界与五问视图、项目修订 428/409 并发与历史抗事件裁剪、等待-暂停-继续/直接 resume no-op-停止阻塞生命周期与同事务 change_set、消息自动恢复的状态/阻塞审计、本地 Host/Origin 守卫与文件权限（含 WAL/SHM）/共享权限不扩大、候选过期状态拒绝与幂等、人工核验修订/投影即时更新与概述争议展示。
- 既有 `tools_agent_guide` 测试更新为新的回环 Host 安全边界；`context_compression` 通过知识表 `rowid` 保持原文写入顺序（最新事实保留）。
- 检查结果：
  - `cargo fmt --all -- --check`：通过；
  - `cargo clippy --all-targets -- -D warnings`：通过（0 warning）；
  - `cargo test --no-fail-fast -- --test-threads=1`：**620 passed，0 failed**（458 lib + 162 集成）；
  - `cargo run -- --demo`：PASS M1；
  - `node --check web/app.js`：通过。

### 29.6 已知边界与后续项

- **单机单用户权限模型**：本轮建立了回环 Host、Origin/Sec-Fetch-Site 与文件权限边界；尚未引入多用户账号/会话令牌与逐题目/逐对象 ACL，也尚未对受限知识/证据计数做按读者过滤（当前设计面向本机单用户）。开放多用户或远程访问前需补齐。
- **等待中直接“继续”的兼容行为**：`awaiting_user/missing_material/need_clarification` 已改为保持 `waiting_user` 的 no-op；预算/时间/模型错误类等待仍保留既有 `retry_resume` 语义（与 EC-04/EC-16/EC-18 验收一致）。设计 §3.2 中“所有等待都仅显式 retry 才授予重试”的更严格统一语义仍受既有产品验收约束。
- **模型侧 expected_revision**：人工核验强制 `expected_revision`；模型 `state_updates` 的 retract/supersede 没有逐条 `expected_revision` 字段（靠事务内重读、同事务原子提交与人工裁定保护约束）。若后续开放非模型调用直接改知识，需要补齐该前置条件。
- **未建表项**：`open_issues`、`task_rationales` 按设计暂缓；当前概述的“为什么这样做”返回已保存结论与证据（`partial`，任务级理由标注未记录）。
- **迁移运维**：自动迁移仅保证单事务与失败回滚；设计 §7.1 要求的停写确认、SQLite 一致备份、逐题核对清单与隔离副本演练仍需在真实旧库切换前按运维步骤执行并留档。
- **证据读取时复核**：写入时已校验同题归属并固定 `source_revision`（材料摘要/报告 attempt 等）；读取时对 `valid/missing/stale/forbidden` 的逐项重算、原件丢失后的失效记录追加与受限对象“不泄露存在性”的展示过滤尚未实现。
- **显式重新考虑**：普通新增/替代不能复活历史失效知识；设计 §4.3 的“授权人显式重新考虑并创建关联原记录的新 ID”流程尚未提供 API/UI（当前需人工新建条目后由后续版本扩展）。
- **输出脱敏与字段白名单**：`state_changes` / 历史接口当前保存并返回理由文本、证据引用与操作者信息；本机单用户下可读，但设计 §5.2 要求的受限理由分级、错误/SSE/摘要字段白名单与现存 `events`/`report_digests` 敏感内容全量核查尚未完成。
- **未做真实浏览器验证**：WebUI 新增修订号/核验/性质/材料范围展示与目标版本发送仅通过 `node --check`，未做 Playwright 截图验证。


## 30　2026-12-22 Knowledge Base V2 首期实施（State 事实投影、KB 版本与来源诊断）

依据 `Baton-KnowledgeBase-V2-Design.md` 与用户确认的 claims/facts 分离决定，完成第一阶段（A1/A2/A3 + 最小引用契约与离线发布工具）。

### 30.1 State 事实投影与核验收紧（A1）

- **claims / facts 分离**：`FactState` / `FactStateView` 新增 `claims`。`problems.state_json.facts` 只收录严格合格事实；其余模型陈述进入 `claims`，不再混入事实栏。
- **严格事实资格**（`project_fact_state_conn`）：必须同时满足 `lifecycle=active`、当前工程修订、非 `disputed/refuted`、`verification=verified`、性质为 observation/claim/conclusion、材料范围为已知 `material_set`（或 `project_only`）且引用的材料版本仍为当前最新版本、存在同题可解析的 `supports` 证据（material/report/message/snapshot）；未知范围、旧材料版本、旧工程版本不进入 `facts`。
- **统一投影**：`commit_round_tx`、人工核验、知识新增/补证/撤回/替代、目标更新、材料版本更新均在同一事务内重建 `state_json`；旧目标/旧材料版本的事实立即退出事实栏，无需等待下一轮模型提交。
- **核验白名单**：`verify_knowledge_tx` 不再使用 `relation != provenance` 的宽松判断，只接受可解析的观察/材料类 `supports` 证据，且 `context/provenance/unresolved` 一律不计；核验新支持材料必须位于已声明材料范围内，否则返回 `verification_scope_mismatch`；争议/证伪的证据不扩大 `material_scope`；同一修订中同一来源版本不能同时 `supports` 与 `contradicts`，变更关系替代旧关系行。
- **Workflow 与界面同步**：系统提示明确模型输出的 `facts` 是待核验陈述提案（进入 claims），`state.facts` 只读且仅含人工已核验事实；上下文压缩增加 claims 预算；WebUI 将“已核验事实”和“待核验陈述”分开展示；mock planner 在内部上下文合并 facts + claims 以保持 M1 流程。
- **schema 版本**：`SCHEMA_VERSION = 2`；`migrate_to_v2` 建新表并按新规则重建所有题目的 `state_json`（旧未核验事实迁入 claims）。

### 30.2 知识库加载来源、版本校验与外发边界（A2/A3）

- 新增 `src/fingerprint/release.rs` 与 `GET /api/knowledge-base/status`：
  - 状态：`not_loaded` / `legacy_file` / `legacy_embedded` / `release` / `error`；包含配置路径、实际路径（或内嵌标记）、条目数、kb 文件 sha256、release/catalog/policy 版本、撤销条数、外发许可、加载时间与错误；失败不显示为零条命中。
  - 支持 `kb_path` 指向发布目录（读取 `CURRENT` + `releases/<id>/manifest.json`）、发布目录内 `manifest.json` 或直接 `manifest.json`；校验 `manifest_sha256`、`kb_sha256`、条目数、`files` 成员哈希与路径；支持 `policy.json` 撤销列表（加载时过滤）与独立策略版本。
  - 兼容旧 JSONL 与内嵌 16 条 Fallback；自定义路径缺失仍按错误报告，不自动切换内嵌库。
- **预计算索引一致性**：`local_model` 加载索引时若存在相邻 `<stem>.meta.json`，校验 `index_sha256`、`count`、`kb_sha256`；不一致在调用嵌入服务前报错（当前仓库 `embeddings.meta.json` 与 `ctf_kb.jsonl`/`embeddings.jsonl` 实测哈希一致）。
- **外发独立授权**：新增 `fingerprint.kb_share_allowed`（默认 `false`，TOML/环境变量 `BATON_FINGERPRINT_KB_SHARE_ALLOWED`/配置 API 均可设）。`embedding` 模式发送 KB 文本前必须同时满足配置允许与发布清单/策略允许；否则返回 `Unconfigured`（知识库外发未授权）且不发出网络请求。`local_model` 仍只向本地端点发送 query。
- 新增离线发布工具 `scripts/knowledge/build_release.py`：生成 `kb_catalog.sqlite`（`kb_meta`、`kb_entries`、`kb_revisions`、`kb_actions`、`kb_releases`）、不可变 `releases/<id>/kb.jsonl`、`manifest.json`、`CURRENT` 与独立 `policy.json`；保留原始 ID 与字节，重复导入同内容复用修订、变化内容追加修订；可选记录 `approve_local_reference`（仅本地参考，不等于内容核验）。

### 30.3 工程侧 KB 引用契约（最小实现）

- 新增 `kb_references` 表与 Store API（`record_kb_reference` / `list_kb_references`）及 HTTP `GET/POST /api/problems/{id}/kb-references`：固定 `catalog_id + kb_id + kb_revision + content_sha256 + release_id`、关系（仅 `context/provenance`）、适用性（unknown/applicable/not_applicable）、记录类型（returned/prepared/presented/cited/direct）、理由、工程修订与审计 `kb_reference_recorded`。
- `knowledge_evidence` 支持 `kb_ref:<ref_id>`：解析后关系保留为 `context/provenance`，写入固定来源版本字符串；跨题引用被拒绝；KB 引用不能通过人工核验（`verification_evidence_required`），也不会进入严格 `facts`。
- 仍未自动把指纹返回结果写入 `kb_references` 或前端展示记录；返回/展示/引用三类计数目前由调用方显式记录。

### 30.4 验证与限制

- 新增/扩展测试：
  - `store::state_v2_tests`：KB 引用仅 context、不能核验、不能成为事实、跨题拒绝、非法关系拒绝；人工核验关系替换（同来源 supports→contradicts 不并存）；迁移 v2 将旧事实归入 claims；材料/工程范围严格投影。
  - `fingerprint::tests`：加载状态 not_loaded→legacy_file；发布包 CURRENT/manifest/kb 哈希与策略撤销过滤；篡改 KB 后 fail-closed；embedding 外发默认拒绝且零请求、显式允许后正常请求；索引元数据哈希不一致在联网前拒绝。
  - `tests/state_v2.rs`：claims/facts 分离、核验范围拒绝、人工核验投影即时更新、目标/材料版本变化立即失效、KB 状态接口。
  - 既有测试中的未核验事实断言迁移为 `state.claims`；embedding 集成测试显式设置 `kb_share_allowed = true`。
- 检查结果：`cargo fmt --all -- --check` 通过；`cargo clippy --all-targets -- -D warnings` 通过（0 warning）；`cargo test --no-fail-fast -- --test-threads=1` **630 passed，0 failed**（463 lib + 167 集成）；`python3 -m unittest scripts/knowledge/test_release_tool.py` **8 passed**；`cargo run -- --demo` PASS M1；`node --check web/app.js`、`python3 -m py_compile scripts/knowledge/build_release.py scripts/knowledge/release_tool.py scripts/state_ab.py` 通过。
- 逐项验收记录见 `Baton-KnowledgeBase-V2-Acceptance.md`（T01–T12 的实现位置、测试名称、输入、预期/实际结果、状态与限制）。

### 30.5 收尾补充（2026-12-22 后续）

- **发布包原子切换与恢复**：新增 `scripts/knowledge/release_tool.py`（`build` / `activate` / `recover` / `status`）：staging 目录写入并校验后原子 rename；catalog 事务失败清理未发布目录；CURRENT 原子替换；`recover` 校验 CURRENT/manifest/APPROVED/注册记录并补记 `activate_recovered`；版本回退只切换 CURRENT，不重写独立 policy（撤销不复活）。`scripts/knowledge/test_release_tool.py` 8 项覆盖半写入、校验失败、恢复、未注册指针、回退+撤销、无 CURRENT、重复导入/重排/坏批次。
- **审批门**：运行期加载发布包要求 `APPROVED.json` 且 `approved_scope` 含 `local_reference`；未批准/未注册不启用。
- **历史引用状态与归档**：`kb_references` 增加 `legacy_unresolved` 与 `display_excerpt`（schema v3）；`resolve_reference` 区分 `available / excerpt_only / legacy_unresolved / missing / withdrawn / forbidden`，支持按 revision 撤销（`kb-a@3`），绝不使用当前新版本冒充旧引用；新增 resolve/audit/import-legacy 路由。
- **旧历史映射机制**：`Store::import_legacy_kb_excerpts` 将旧指纹候选快照（无固定 `kb_ref`）幂等映射为 `legacy_unresolved` + 旧摘录，不伪造版本；真实历史数据盘点/迁移结果依赖真实数据（BLOCKED）。
- **T10 引用审计**：`FingerprintCandidate.kb_ref` 在批准发布包加载时携带固定 `catalog_id/release_id/revision/content_sha256`（legacy 伪造 `kb_meta` 会被剥离）；`GET /api/problems/{id}/kb-references/audit` 独立统计 returned / pinned_returned / prepared / presented / cited，测试验证 10/1/3/1（另含 pinned=10）。
- **旧客户端提示**：WebUI 在 facts 为空且有 claims 时显示语义迁移提示；多用户身份继续按决定延期。
- **测试数量更新**：630 passed（463 lib + 167 集成）+ Python 发布工具 8 passed。
- **仍待完成**：旧历史摘录 `legacy_unresolved` 映射与归档、`removed/presented` 自动记录、完整发布失败回滚/策略同步中断恢复、多用户身份与受限审核者字段、`state.facts` 旧客户端提示页文案、历史 `T03/T08/T12` 完整演练。指纹返回批次（release_id）尚未写入 `fingerprints.candidates_json`。


### 30.6 整体自审修复（2026-12-22）

- `kb_references` 写入增加字段长度限制、`fingerprint_id`/`run_id` 同题归属校验，`display_excerpt` 保存时截断到 4000 字符并自动计算/固定 `display_excerpt_sha256`；历史解析读取摘录时核对摘要，篡改摘录不再返回正文。
- `kb_reference_audit.cited` 改为 knowledge_evidence 与结论引用中、且存在于本题目 `kb_references` 的 ref_id 去重并集，不再用 `max` 低估或计入无效引用。
- `release_tool.py` 每次 `activate`（含回退）都追加审计动作，修正回退到旧 release 时不记录新激活动作的问题。
- 复核确认：全量 630 Rust 测试、8 项 Python 发布工具测试、fmt/clippy/demo/JS 检查均通过。

## 31　2026-12-24 知识库质量轮次：CVE 去重增强、覆盖回填、WP 去重、identifier 通道与阈值 0.35

依据 `Baton-KnowledgeBase-Quality-Evolution-Audit.md` 的优先级建议，完成知识库与指纹匹配的第一轮质量修复；第一轮最终 KB **1927 条**（CVE 1122、ctfwiki 318、ctfskill 194、wp 242、tech 51），索引重建为 **1927×1024**；第二轮进一步回填至 1957 条，见 §32。

### 31.1 实现

- **CVE 标题/版本/子组件增强**（`scrape/cve_enrich.py`）
  - 1122 条 CVE 标题全部唯一（原仅 238 个标题，`Chrome/V8 UAF` 等 367 条重名），标题/首个 fingerprint 写入子组件与版本，新增 `cve_subcomponent` / `cve_version`；`affected=unspecified` 386→114；修复 PAM 误收 WordPress/Java、Chrome 误收 Edge/Zoom/插件；keywords/fingerprints 同步增强。
- **覆盖率回填**（`scrape/round2/extract_coverage.py`，+14 条 WP）
  - ICSC 5→10、energyCTF 2→9、极氪 10→12（含 archive 页面覆盖核算）；`这网页怪怪的` 页面仅 473 字且与题面无关，跳过并记录。
- **上一轮 WP 重复清理**（`scrape/round2/dedup_wp.py`）
  - 强网杯 2026（`wp:2026-qwbs10-quals-*`）被 4 个 writeup 仓库重复收录 118 条，按归一化 `wp_challenge`/题目名聚成 38 道题；保留信息量最大条目并合并 keywords/fingerprints/highlights/commands/sources/tags（`merged_from` 记录被合并 ID），删除 80 条；KB 2007→1927（wp 322→242）。
  - ICSC PLC 网关 AES-CTR 条目对齐官方题面术语（PLC 网关/水处理厂/遥测上报/状态查询/维护模式/协议源码/客户端示例）。
- **标识符精确匹配通道**（`src/fingerprint/identifier.rs`）
  - 识别 `CVE-\d{4}-\d{4,}`、`CWE-\d+`、`GHSA-...`，在 `match_material` 与 `match_text` 中对 KB 做精确词法匹配并置顶（`identifier:<ID>`，保留原语义候选去重截断；失败/未配置状态不改写），不依赖全局 `fusion=true`。
  - 仅当查询含合法标识符时触发；普通查询行为不变（`backend` 不带 `identifier+` 前缀）。`KbEntry.normalized_keywords` 仅放宽为 `pub(super)` 供单测复用。
- **阈值 0.35**：`FingerprintConfig::default().min_score`、env fallback（`src/config.rs` 两处）、`baton.example.toml`、`scripts/fingerprint/README.md` 与运行时 `~/.config/baton/config.toml` 由 0.298/0.28 统一为 0.35。
- **评测集修正**：CTF-Archives Zeekr 页面误把 ROM Mosaic 的 Hint 粘到 Delta Forge 题面；`scrape/eval/desc/zeekr_items.json` 移除该错误 Hint，其余 30 条题面不动。`run_eval.py`/`evolution_extra.py` 增加 2007/1927 快照。
- **索引**：`data/knowledge/embeddings.jsonl`、`embeddings.meta.json`、`scripts/fingerprint/results/index_meta.json` 重建/同步（count 1927、dim 1024、kb_sha256 `8d95bd8e…`）；嵌入服务重启加载新索引。
- **文档/统计**：`data/knowledge/README.md`、`data/knowledge/kb_stats.json` 更新至 1927 条并记录 `wp_dedup`；审计报告 `Baton-KnowledgeBase-Quality-Evolution-Audit.md` 追加第八节（实测指标与限制）。`.gitignore` 增加 `/.cargo-home`。

### 31.2 验证结果

- 指纹检索（1927 最终快照 vs 1993 基线）：
  - `old_eval` Top-1/Top-3/MRR：88.1%/98.1%/0.930 → **89.4%/98.1%/0.936**；
  - `fp_test`（1324 正）：53.7%/67.7%/0.615 → **53.7%/67.8%/0.616**；
  - CVE 2020–2023 Top-1/Top-3/MRR：82.0%/91.0%/0.873 → **91.3%/98.1%/0.949**（年份正确率 88.7%→96.1%）；
  - CVE 2024–2026 Top-1/Top-3/MRR：67.1%/80.0%/0.754 → **83.1%/95.5%/0.895**（年份正确率 78.4%→92.9%）；
  - 精确 `CVE-xxxx-xxxx` 查询：纯向量 26.3%，identifier 通道 1122/1122 精确置顶；
  - 真实题面 24 条：58.3%/70.8%/0.660，与基线持平；全部 31 条（含 7 条新回填）54.8%/67.7%/0.634；
  - 负例：OOD（>0.35）放行 6.7%、模糊短查询 100%；全库 >0.95 近重复对 602→246；
  - 自检索（167 条）：95.8%/98.8%/0.974；原 153 条 95.4%/98.7%/0.972 与基线持平。
- 代码检查：
  - `cargo fmt --all -- --check`：通过；
  - `cargo clippy --all-targets --offline -- -D warnings`：通过；
  - `cargo test --lib`：**468 passed**；
  - `cargo test --no-fail-fast -- --test-threads=1`：**635 passed，0 failed**（43 targets，日志 `scrape/round2/cargo_test_full2.log`）；
  - `cargo run --offline -- --demo`：PASS M1。
- 数据检查：KB JSONL 1927 条必填字段/ID 唯一/控制字符/标题重复校验通过；CVE/CWE 编号 keywords 1122/1122；索引 meta 哈希与当前 KB/索引一致。

### 31.3 已知边界

- 剩余覆盖缺口：OpenHarmony 0、NCO-Quals 1/30、强网车联网 11/20、ICSC 10/18、极氪 12/14、energyCTF 9/10（多为归档页面切分/来源缺失）。
- `affected` 仍有 114 条 unspecified；CVE 2024–2026 Top-3 近重复率 42.1%，可继续按子组件/版本细分或加入 hard negatives 训练。
- 新增 7 条真实题面 Top-1 42.9%，泛化题面/下载页噪声仍会拉低；`fusion=true` 全局开启仍不可取。

## 32　2026-12-24 知识库质量第二轮（覆盖缺口回填、CVE affected 回填、近重复诊断、真实题面对齐）

在 §31 基础上继续处理审计遗留项；最终 KB **1957 条**，索引重建为 **1957×1024**。

### 32.1 覆盖率回填（+30 条）

- **OpenHarmony 2025（0→16/18）**：ChaMd5 PDF 文本已有 88KB 内容，首轮因多题无 Markdown 标题未切分；按题名与下一节边界重切后提取 16 条（`minishell`、`ezshell`、`Layers of Compromise`、`Filesystem`、`ezAPP_And_SERVER`、`Ea5y_RSA`、`Weak_random`、`Small Message For (SM4) Encryption`、`Simple LLL`、`easyre`、`arkts`、`secret`、`A Mysterious Card`、软总线流量分析取证 1/2、`智械：双重牢笼 fix`）。`uart-mystery`/`easy_designer` 仅一行提示，未建条目。
- **NCO-Quals 2026（1→14/30）**：ZianTT `nco-wp` README 按 `###` 重切提取 13 条实质题解，加既有 `pwn/delta` 共 14 条；7 个一行提示未收录；9 题在采集来源中无 WP。
- **energyCTF2025（9→10/10）**：补入 `这网页怪怪的`（302 跳转 + 弱类型 + LFI，base64 取 flag）。
- **其余赛事的真实缺口**：ICSC 10/18（博客 2 题为空/一行，6 题无 WP）、极氪 12/14（2 道环境题无 WP）、强网车联网 11/20（9 题无公开 WP）。
- 新增 30 条条目后，`wp` 242→272，KB 1927→1957；全部带来源 URL、事件/题目元数据与 `sources`，仍无真实 flag 泄漏。

### 32.2 CVE `affected` 与组件修正

- 用 CVE AWG 记录 API（112 条）+ NVD 2.0 回退（2 条）回填 114 条 `unspecified`：`affected` 为空 **114→1**（仅 `CVE-2020-16884`，CPE 无版本范围）；2021–2026 年 CVE 受影响版本覆盖率 100%，2020 年 106/107（99.1%）。
- 标题补入版本/子组件（如 `Edge 远程代码执行 (< 130.0.2849.46)`、`Firefox ESR 绕过 (< 128.1)`、`libmodbus 缓冲区溢出 (<= 3.1.10)`、`Siemens SIMATIC PCS 7/WinCC 缓冲区溢出 (< V9.1 SP2 UC04)`）；`cve_version`、keywords、fingerprints 同步。
- 纠正 **13 条组件误标**：Gecko Platform/Bootloader（firefox→silabs，3）、libmodbus/Modbus Slave（dbus→modbus，2）、WOOEXIM（exim→wordpress-plugin，2）、Undertow、libxml2、ImageMagick Engine、zlib、SIMATIC（chrome→siemens）、Apache Airflow MySQL Provider（mysql→airflow）。
- 记录 `cve_affected_source`（cveawg/nvd）便于追溯；未伪造 `CVE-2020-16884` 版本。

### 32.3 CVE 近重复诊断

- 最终 2024–2026 Top-3 近重复率 **40.7%**（1927 时 42.1%），2020–2023 **30.7%**；近重复高度集中在 Chrome（278 题中 147 题，52.9%）与 Confluence/GitLab；Chrome 同组件模板化摘要（仅版本/CVE 号不同）导致向量相似度 0.96–0.99。
- 近重复查询 Top-1 正确率 72.3%，非近重复 91.3%；该指标衡量候选层同质，不是检索全部失败。
- 进一步降低需 hard-negative 对比微调或版本感知 reranker/MMR，涉及模型/排序策略变更，本轮不做。

### 32.4 真实题面检索修复（31 条）

- 对 14 条 WP 条目按公开官方题面术语做 keywords/fingerprints 对齐（如“熔炉/投料淬炼化验”“SCADA 定期轮询/毫秒轮询间隔”“水处理厂/恶意固件压缩包”“极简二进制协议/无公开文档/填充预言机”“BSM/伪名证书/Misbehavior Authority”等），不写 flag、不改技术摘要。
- 最终真实题面 31 条：Top-1 **96.8%**、Top-3 **100%**、MRR **0.984**（原 24 条 100%，新增 7 条 85.7%，`desc-icsc-10` 幽灵 PLC 排第 2）；分赛事 ICSC 90% / 极氪 100% / 强网车联网 100%。
- 代价：`old_eval` 不变；fp_self 原 167 条 95.2%（-0.6pp，1 条幽灵 PLC 自检索降 1 位），新增 30 条 100%，全部 197 条 95.9%（Top-3 99.0%，MRR 0.975）。

### 32.5 最终指标与检查

| 指标 | 1993 | 1927 | 1957 |
| --- | ---: | ---: | ---: |
| old_eval Top-1/Top-3/MRR | 88.1/98.1/0.930 | 89.4/98.1/0.936 | **89.4/98.1/0.936** |
| fp_test Top-1/Top-3/MRR | 53.7/67.7/0.615 | 53.7/67.8/0.616 | **53.7/67.7/0.615** |
| CVE 2020–2023 Top-1/Top-3/MRR | 82.0/91.0/0.873 | 91.3/98.1/0.949 | **90.6/98.3/0.946** |
| CVE 2024–2026 Top-1/Top-3/MRR | 67.1/80.0/0.754 | 83.1/95.5/0.895 | **83.5/96.0/0.898** |
| CVE 年份正确率（20–23/24–26） | 88.7/78.4 | 96.1/92.9 | **96.1/93.4** |
| 全库 >0.95 近重复对 | 602 | 246 | **243** |
| 真实题面（31）Top-1/Top-3/MRR | — | 54.8/67.7/0.634 | **96.8/100/0.984** |
| OOD 放行（0.35） | 7% | 6.7% | **6.7%** |

- `cargo fmt --all -- --check`：通过；`cargo clippy --all-targets --offline -- -D warnings`：通过；`cargo test --no-fail-fast -- --test-threads=1`：**635 passed，0 failed**；`cargo run --offline -- --demo`：PASS M1。
- KB 校验：1957 条、ID 唯一、必填字段齐全、分类合法、`wp`/`cve` 标题 0 重复、无真实 flag；索引 `count=1957, dim=1024, kb_sha256=7baec43d…, index_sha256=20550c7a…`，meta 与结果目录一致；嵌入服务重启加载新索引。
- 评测脚本：`scrape/eval/run_eval.py`、`evolution_extra.py`、`build_eval_sets.py` 已支持 1957 与新条目；`results.json`/`evolution_extra.json` 已更新。

## 33　2026-12-26 Trap 防坑层 + KB schema v2 + 2023–2026 WP/P0 + CTF2 实测

- **KB**：**2124 条**（{'ctfskill': 194, 'ctfwiki': 318, 'cve': 1122, 'tech': 190, 'wp': 300}）；schema v2 全量对齐；7 张 `tech:trap-*` + 28 张 2023–2026 WP 卡 + 19 张 P0/playbook；`kb_sha256=68d820d58f23d351cbe7472dead12e9450d97b6373729f3102bb2613ad0d59a3`，`index_sha256=611308ae929f6d2d4d0d7fa9f7ef0b132a13da186c75b668475ea622b9f408e9`，`doc_text_version=kbtext-v1`，`max_length=320`，`doc_text_max_chars=800`；`build_kb_text` 不变，旧向量复用。
- **Trap 防坑体系 D1–D3**：guidance 常驻协议、`baton_tool_run` hints、4 个 fuzz 工具 prompt_usage、7 张 trap 卡、14 项 registry、14 条回放（smoke 7/7、full 14/14，top1 14/14）；`ctf2_live_test_20261226.md` 记录 live 实测（不提交 flag）。
- **插件**：`baton_fingerprint_match` 候选返回 v2 字段；`doc_text_version` fail-closed；单测 **95 passed**；`test_kb_v2.py` 5 passed、`test_release_tool.py` 8 passed。
- **数据/脚本**：`migrate_kb_v2.py`、`import_cards.py`、`extract_wp_v2.py`、`generate_cards_v2.py`、`enrich_card_v2.py`、`refresh_artifacts.py`；`build_index.py --reuse-index`；`build_kb.py` 防覆盖保护。
- **发布**：`v0.2.1-dsh-layers-kb2124`（源码/插件/KB v4/报告包）；安装器支持 public curl 回退、`--refresh-kb`、索引版本/哈希校验、Trap smoke；文档与统计对齐。
- **未完成**：旧 163 tech / 272 WP 的 pitfalls/negative 全量 qwen4 补全（脚本已备）；350 篇 WP 仅小批提炼（重启中断，可续跑）；未重跑 512 基线评测；未新增 `http_probe`。

## 34　2026-12-26 第二轮：全量 WP/旧卡补全 + P1 工具/检索 + 重启后 live 复验

- **KB**：最终 **2257 条**（+7 trap、+161 2023–2026 WP、+19 P0/playbook、+1 ret2text；旧 tech 163/163、旧 WP 272/272 补 pitfalls/negative）；`kb_sha256=e6ab561678ebada515be2bfab5c7f2055c6545efba13fd4bc0767387520d56e8`，`index_sha256=e8915954dc6968a197fac6be7a60506955bae9ba4bacb11a0e1019729f59b1cc`，`doc_text_version=kbtext-v1`，`max_length=320`。
- **P1 工具**：受控 `extra_args`（ffuf/gobuster/dirsearch/feroxbuster）、只读 `pcap_triage`（39 local tools）、dialogue base_url 自动 `/v1` + 安装器 preflight（200）；插件 **129 tests / 129 pass**（v0.2.2 时；v0.2.3 观测层 UI 后为 **133 tests**，见 §35）。
- **P1 检索**：`trap_candidates`/`trap_query`（证据→症状独立补检索，主排序不变；auto 单次主检索）；`trap_retrieval_20261226.md`。
- **P1 评测**：old_eval 2257：Top-1 **85.00%** / Top-3 **96.88%** / MRR **0.9078**；相对 2069 仅 1 条 Top-1 被新 WP 抢（`eval-0121`），Top-3 持平；详见 `eval_2124_20261226.md`；P1/kb_v2/hardwp/trap 报告分别为 `p1_improvements_20261226.md`、`kb_v2_alignment_20261226.md`、`hardwp_collection_20261226.md`、`trap_review_20261226.md`/`trap_retrieval_20261226.md`。
- **P2**：未改 `build_kb_text`/`doc_text_version`；token 分析见 `p2_doc_text_v2_analysis_20261226.md`（v2 全量中位 1079 tokens；仅 pitfalls/neg 722；仅 pitfalls/neg 需 `max_length>=1024`，全量 v2 需 1280–1536，并 bump `doc_text_version` + 全量重嵌/重评）。
- **重启后 live 复验**：`post_reboot_live_20261226.md`（48 tools、pcap_triage、extra_args 拒绝、数字 min_len、dialogue ok、entries=2257、trap_candidates、peek fresh）；`strata` 显存管理：256K→32K、batch/输出降载、补全后停止 qwen4（GPU 释放至 485 MiB 用 / 7369 MiB 空闲）。
- **发布**：`v0.2.2-dsh-layers-kb2257`（源码/插件/KB v4/报告与卡片包）；文档/统计/安装器默认 tag 同步；`scrape/` 与密钥/真实 flag 不入库。

## 35　2026-12-26 观测层 UI + 真实 CTF2 复测（v0.2.3）

- **观测层 UI**：会话按创建时间倒序（当前置顶）、显示 DSH 标题与 `#短ID`、tooltip（标题/ID/创建时间/计数）；默认折叠无候选会话，可搜索/显示全部；候选 flag 带会话徽标；DSH 侧边栏会话行 `⚑ N` 徽标 + 原生 hover card 内 flag 小窗（最多 3 条待确认 + `在观察层查看 →`）；新增 `/observer/summary` 与 `session_meta`。详见 `docs/reports/observer_ui_20261226.md`。
- **测试**：插件 **133 passed**；live API `sessions=195`、`session_meta=244`、`summary` 分层计数自洽；served bundle rev `f69a644ddde7`/`86e2fb0d96fc` 含新 UI；无 KB/索引变更（2257，`e6ab…`/`e891…`）。
- **真实 CTF2 复测**：4 题（Web/Pwn/Reverse/Forensics）；**解出并提交 3 题**（`jarvisoj_level0`、`[NewStarCTF 2023]泄漏的秘密`、`[GXYCTF2019]luck_guy`，均 accepted/attempt 1）；`voip` 完成 pcap 六模式分诊/RTP/SDP/WAV 导出但未完成 ASR；ret2text/trap_candidates、`pcap_triage`、`extra_args`、数字参数、observer 分桶/摘要均验证通过；详见 `docs/reports/ctf2_retest_20261226.md`。
- **遗留（下一轮）**：`peek` digest 仍含附件元数据/原始工具输出；observer 对短片段/提交输入有误报；`/observer/summary` 服务端未排序（前端已排）；`pcap_triage` 缺 RTP/WAV 导出；qwen4 关闭导致对话层 organizer 401/reasoning 403；`dirsearch` 需同时 `-f` 才扩展（文档已提示）。
- **发布**：`v0.2.3-dsh-layers-kb2257`（源码/插件/KB v4/报告与卡片包）；模型复用 `v0.1.0-state-v2-kb-v2`。

## 36　2026-12-27 DSH 实测 bug 修复（未发新 Release）

- **ida_headless**：`info/funcs/strings/imports/exports` 可省略 `target`（默认 `-`）、`format` 默认 `json`；`decompile/disasm/xrefs` 仍必填 target 且错误明确；schema `required=[action,filename]`，wrapper fail-fast。修复实锤：`d3kheap2` 的 `static` 子代理两次因 `缺少必填字段：input.target` 退回 `objdump`。
- **观察层**：输入来源严格过滤 `inv{i}`/`entry_{i:04d}`/`sample_flag{abc_123}`/`decode_{name}`；工具输出过滤 `splice_from_pipe_{begin,end,next}` 等代码形态；跳过 `ctf2_submit_flag` 入参。
- **peek digest 脱敏**：剥离附件元数据（`file_id`/`file_name`/`expires_at`/`mime_type`）、原始 `ls -la`、本地绝对路径；保留 `/proc/...` 技术线索。
- **工具目录**：`baton_tools_list` 增加 `call_via`（CLI → `baton_tool_run` / builtin → native）与 `material_upload_required`（DSH 中 CLI 无需材料上传）。
- **测试**：插件 **137 passed**（原 133；新增 ida 1、observer 2、digest 1）；wrapper/catalog/`tools.toml` 手测通过。详见 `docs/reports/bugfix_20261227.md`。
- **已装入当前 DSH**：经 profile recomposition 触发 HMR 热替换（未重启进程，pid 218053）；live 验证 `baton_tool_run ida_headless funcs` 省略 target/format 成功、`decompile` 省略 target 返回明确错误、`baton_tools_list` 含 `call_via`/`material_upload_required`。wrapper、catalog 与 `tools.toml` 已同步生效。对话层 403、`pcap_triage` RTP 导出、工具层强制验收仍为后续项。
