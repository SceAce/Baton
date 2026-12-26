# KB schema v2 对齐、候选透传与增量索引记录

日期：2026-12-26｜分支：`feat/dsh-baton-layers`｜基线：`3c60aac`

## 1. 变更范围

- **KB**：`data/knowledge/ctf_kb.jsonl` 从 2069（旧 schema）迁移到 schema v2；最终 **2124 条**（+7 trap、+28 WP、+19 P0/playbook、+1 ret2text；并对 3 张高频旧卡补全 v2 字段）。
- **v2 字段**：`schema_version=2`、`difficulty`（entry/medium/hard）、`when`、`steps`、`verify`、`pitfalls`、`negative_result_checks`、`trap_tags`、`evidence_wp`、`review_status`；`tech_kind` 对 tech 卡保留/推断（新增 `trap`/`playbook`）。
- **旧元数据回填**：迁移时补齐旧 WP/CVE/tech 缺失的 `generated_by`/`license`/`source_repo`/`source_path`/`updated_at`/`source_commit`/`highlights`/`sources`；`license="see-sources"` 明确表示外部来源未逐仓库判定许可证。
- **不变量**：`build_kb_text`（title/summary/keywords/fingerprints/excerpt/category/commands，800 字/320 token）**保持不变**；旧 2069 条文档文本哈希 0 条变化，向量全部复用；仅新增/变更文本的卡片增量编码。`doc_text_version="kbtext-v1"` 写入索引 meta；插件加载时校验，不匹配 fail-closed。
- **候选透传**：`FingerprintCandidate` 新增 `when/highlights/steps/verify/pitfalls/negative_result_checks/commands/trap_tags/difficulty/tech_kind/evidence_wp/review_status`；`highlights`/`verify` 不再因与 `steps`/`commands` 重复而被隐藏。`local`/`local_model`/`embedding` 三种后端统一接入；`fusion` 保留字段。
- **工具**：`baton_tool_run` 新增 `hints`（非零退出/超时/截断/Web scanner 空结果时提示 partial output、去过滤复核、软404/二进制 200）；Web 4 个 fuzz 工具的 `prompt_usage` 带具体坑点。
- **文件**：`scripts/fingerprint/{common.py,build_index.py,evaluate.py}`、`scripts/knowledge/{kb_common.py,build_kb.py,migrate_kb_v2.py,import_cards.py,enrich_card_v2.py,extract_wp_v2.py,generate_cards_v2.py,refresh_artifacts.py,test_kb_v2.py}`、`dsh-plugins/baton-layers/src/{types.ts,index.ts,guidance.ts,tools.ts,fingerprint/{local.ts,local_model.ts,embedding.ts}}`、`lib/client.js` 未变（本阶段不涉及 UI）；文档/安装/发布脚本同步。

## 2. 验证结果

- `migrate_kb_v2.py --check`：全部条目 v2 校验通过（含 `validate_final_entry` 0 失败；2 组旧 tech 重复关键词已去重）。
- `refresh_artifacts.py --check`：重复 ID/分类/难度/审核状态/`evidence_wp` 引用/残留 flag 模式均 0 错误。
- `build_index.py --reuse-index`：迁移阶段 2076/2076 复用；新增卡片只编码新增/变更项；`embeddings.meta.json` 与 `scripts/fingerprint/results/index_meta.json` 同步。
- `evaluate.py` 复用索引条件新增 `entry_doc_hashes`/`max_length`/`doc_text_max_chars`/`doc_text_version`/`index_sha256` 校验（历史 512 基线评测不覆盖，保留旧文件）。
- 插件单测 `node --test test/*.test.ts`：**95 passed**（新增 v2 解析/透传、`highlights` 不隐藏、`doc_text_version` fail-closed、hints、guidance Trap 协议）。
- Python：`test_kb_v2.py` 5 passed、`test_release_tool.py` 8 passed。
- Trap 回放：`scripts/eval/run_trap_eval.py --tier smoke` 7/7、`--tier full` 14/14（基线见 `data/knowledge/eval/trap_baseline.json`；最终 KB 重跑）。
- 安装器：`--check-only` 增加 `kb_sha256`/`index_sha256`/`doc_text_version`/`max_length`/`doc_text_max_chars`/`entry_doc_hashes`/`kb_stats.total_entries` 校验、trap 卡 + v2 字段 smoke、trap replay smoke；`--refresh-kb` 支持刷新已有 KB；public 仓库支持无 gh 时 curl + SHA256SUMS。

## 3. 未在本次完成 / 后续

- 旧 `tech:`（163）/旧 `wp:`（272）的 `pitfalls`/`negative_result_checks` 全量 qwen4 补全：脚本 `enrich_card_v2.py` 已就绪（含 concise 模式与检查点）；本次已补 3 张 CTF2 高频旧卡（`tech:php-deser-thinkphp`、`tech:pwn-ret2libc`、`tech:crypto-rsa-common-attacks`），其余旧卡仍为派生/空字段（`pitfalls` 非空 58 条 = 7 trap + 28 WP + 19 P0 + 1 ret2text + 3 补全）。
- `build_kb_text` 未纳入 v2 字段：旧卡 320-token 截断/全量重嵌与评测基线不在本轮范围；如需让 pitfalls/步骤进入向量，需 bump `doc_text_version`、提高 `max_length`（320→512/640）、重跑评测并按 README 全量重建。
- 旧 512 基线 `eval_metrics.json`/`eval_report.md` 未覆盖；新增卡片对 old_eval/Top-1 的影响见后续评测（本轮重点为字段/候选/回放/安装一致性）。
