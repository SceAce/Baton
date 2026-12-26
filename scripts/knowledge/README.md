# CTF 知识库构建脚本（`scripts/knowledge/`）

本目录实现 Baton“CTF 知识库构建”工作流：从公开来源抓取/缓存资料 → 结构化抽取候选条目 → 本地 Qwen4 批量摘要/分类/关键词/材料指纹增强 → 合并校验 → 分类概述 → 合成检索评测集。所有原始仓库与中间检查点都放在**仓库外**缓存目录，仓库内只提交最终小型数据文件与锁定清单。

> 本工作流不修改现有 `src/`、`web/`、`Cargo.toml`，也不修改旧知识库 `data/knowledge.jsonl`（16 条，测试依赖）。新知识库位于 `data/knowledge/`。

> **重要（2026-12-26 起）**：`build_kb.py` 仍只读取旧的 512 行 `candidates.jsonl` 缓存，**不要直接重跑**，否则会把已扩展的 KB（WP/CVE/tech/trap + v2 字段）覆盖回 512 条。扩展后的 KB 请用 `migrate_kb_v2.py`、`import_cards.py`、`enrich_card_v2.py`、`extract_wp_v2.py`、`generate_cards_v2.py` 维护，并用 `refresh_artifacts.py` 刷新 `kb_stats.json` / `sources_lock.json`；索引用 `scripts/fingerprint/build_index.py --reuse-index` 增量更新。

## 数据来源

| 来源 | 仓库 | 许可证 | 用法 |
| --- | --- | --- | --- |
| CTF-Wiki（中文文档） | <https://github.com/CTF-Wiki/CTF-Wiki> | **CC BY-NC-SA 4.0**（非商业、相同方式共享） | `docs/zh/docs/**/*.md`；图片与 `docs/zh-tw` 翻译重复不下载 |
| ljagiello/ctf-skills | <https://github.com/ljagiello/ctf-skills> | **MIT** | 全部 `ctf-*/**/*.md`、`solve-challenge/**/*.md` 与相关脚本说明 |

注意：CTF-Wiki 的许可证是 **CC BY-NC-SA 4.0**（不是 MIT）。详情与合规提示见 `data/knowledge/README.md` 与 `data/knowledge/sources_lock.json`。

## 环境要求

- Python 3.10+（当前环境 `/home/sceace/Tools/PyVenv/bin/python3`，Python 3.14）。
- `git` 可用（抓取阶段）。
- 标准库即可运行；若安装了 PyYAML 会用 `yaml.safe_load` 解析 frontmatter，否则自动退回简单 `key: value` 解析。
- 完整增强阶段需要本地 OpenAI 兼容端点（默认 `http://127.0.0.1:8080/v1`，模型 `qwen4-35b-a3b-gsq-rco-iq3_xxs`，由主代理启动；脚本不会启动/停止模型服务）。若端点未就绪，`preflight()` 会对 `/v1/models` 做有限轮询后报错退出。

## 脚本一览

| 脚本 | 作用 |
| --- | --- |
| `fetch_sources.py` | 仓库外缓存抓取：`git clone --depth 1 --filter=blob:none --no-checkout` + `sparse-checkout --no-cone`，只检出 Markdown/许可证/skill 脚本；记录 commit、分支、提交日期、稀疏规则与许可证到缓存元数据与最终 `sources_lock.json`。支持重复运行复用、`--update` 重新拉取、失败重试。 |
| `kb_common.py` | 公共库：Markdown/frontmatter/脚本解析、标题/摘要/命令/链接/关键词/标签/指纹抽取、类别映射、来源与 URL 构造、脱敏（密钥/flag 模式）、分块与摘要输入构造、模型输出校验与最终条目校验。 |
| `extract_candidates.py` | 解析缓存来源为统一候选（`~/.cache/baton/knowledge-work/candidates.jsonl`）：过滤 CTF-Wiki 空/占位/元页面；按类别配额与轮转分组挑选模型目标；记录覆盖/跳过统计到 `candidate_stats.json`。 |
| `qwen_client.py` | 本地 Qwen 客户端与检查点：读取 `~/.pi/agent/models.json` 的 `qwen4-local` key（绝不打印/落盘）、`/v1/models` 预检、JSON-only 调用、超时/HTTP/截断/校验失败重试、`Checkpoint`（JSONL 追加、断点续跑、损坏行恢复）。 |
| `qwen_enrich.py` | 对模型目标批量增强：并发 2–4（默认 2）、提示词约束严格 JSON 与脱敏；长文按标题分块选取代表性片段；对最长的 10 篇高价值长文执行最多 3 块 chunk 摘要 + 合并摘要的 map-reduce；检查点 `qwen_entries.jsonl`；失败回退脚本字段。 |
| `build_overviews.py` | 读取最终 KB，为 10 个类别生成概述/关键主题/常见材料指纹（本地 Qwen4，带检查点），写 `~/.cache/baton/knowledge-work/category_overviews.json`；随后重跑 `build_kb.py` 写入统计与 README。 |
| `build_eval_queries.py` | 从 KB 分层抽样目标条目（默认 120 条 × 2 查询），用本地 Qwen4 生成“材料指纹 → target_kb_id”合成评测查询，按目标条目划分 `dev`/`test`，写 `data/knowledge/eval_queries.jsonl`；带检查点与脚本回退。 |
| `build_kb.py` | 合并候选 + 模型检查点（无模型时回退纯脚本字段），校验唯一 ID/必填字段/HTTPS 来源/非空去重关键词，写 `data/knowledge/ctf_kb.jsonl`、`kb_stats.json`、`sources_lock.json`、`README.md`。 |
| `migrate_kb_v2.py` | 把 KB 迁移到 schema v2（新增 `difficulty/when/steps/verify/pitfalls/negative_result_checks/trap_tags/evidence_wp/review_status`，并回填旧 WP/CVE/tech 元数据）；**不修改 `build_kb_text` 输入字段**，幂等，支持 `--check/--dry-run/--write`。 |
| `import_cards.py` | 校验并导入新卡片 JSONL（trap/P0/playbook/WP），拒绝重复 ID（除非 `--replace`），要求新卡 `sources>=2` 与 v2 字段完整；新卡追加在 KB 末尾以配合增量嵌入。 |
| `enrich_card_v2.py` | 用本地 qwen4 为已有卡片补 `pitfalls/negative_result_checks`（或完整 v2 字段）；不修改 `build_kb_text` 输入字段；检查点 `scrape/enrich_v2_checkpoint.jsonl`。支持 `--only-missing`、`--batch-size N`（多卡一次调用，仅 pitfalls/negative）、`--no-think`（`chat_template_kwargs.enable_thinking=false`，本机实测快 3–5 倍且质量可用）；失败自动退回单卡重试。 |
| `extract_wp_v2.py` | 从 `scrape/hardwp/selected.jsonl` + 页面正文提炼 2023–2026 高难 WP 为完整 v2 卡片（含步骤/坑点/负结果复核）；真实 flag/ticket 先脱敏；增量追加 `scrape/hardwp/cards_v2.jsonl` 并支持断点续跑；支持 `--difficulty hard|medium` 与 `--no-think`（本轮 medium 用 no-think ~19s/张，hard 用 thinking ~65s/张）。 |
| `generate_cards_v2.py` | 按 `docs/reports/cards/p0_specs_20261226.json` 的人工大纲 + 已知 KB/新 WP 证据生成 P0 技法卡与 4 张组合 playbook；sources/evidence 由脚本填入，不由模型编造。 |
| `refresh_artifacts.py` | 只读 `ctf_kb.jsonl` 重算 `kb_stats.json`、更新 `sources_lock.json` 总数/扩展来源说明；做 v2 字段、重复 ID、`evidence_wp` 引用与残留 flag 模式校验；不读写 512 candidates。 |
| `p2_doc_text_analysis.py` | 只读 tokenizer 分析：当前 `build_kb_text` 截断率、v2 字段拼入后的 token 分布，用于评估是否 bump `doc_text_version`/`max_length`；写 `docs/reports/p2_doc_text_v2_analysis_20261226.md`。 |

## 默认路径与环境变量

| 用途 | 默认 | 覆盖方式 |
| --- | --- | --- |
| 来源缓存（原始 sparse checkout + 元数据） | `~/.cache/baton/knowledge-sources/` | `--cache-dir` 或 `BATON_KB_CACHE_DIR` |
| 工作目录（候选、检查点、统计） | `~/.cache/baton/knowledge-work/` | `--work-dir` 或 `BATON_KB_WORK_DIR` |
| 最终数据目录 | `<repo>/data/knowledge/` | `--out-dir` |
| 模型端点 | `http://127.0.0.1:8080/v1` | `QWEN4_BASE_URL`（或 qwen_client 默认） |
| 模型 ID | 从 `~/.pi/agent/models.json` 的 `qwen4-local` 读取 | `QWEN4_MODEL` |
| API Key | 运行时从 `~/.pi/agent/models.json` 的 `qwen4-local.apiKey` 读取 | `QWEN4_API_KEY`（两者都不写入仓库/日志/检查点） |

**密钥安全**：脚本不会打印 API key，也不会把请求头/密钥写入日志、检查点、统计或知识库。源文本与模型输出在入库前执行密钥/flag 模式脱敏（`[REDACTED]`、`[REDACTED_FLAG]`、`[REDACTED_PRIVATE_KEY]` 等）。

## 完整复现流程

```sh
# 0) 确认本地模型已由主代理启动（不重复启动/停止）
curl -s -H "Authorization: Bearer $QWEN4_API_KEY" http://127.0.0.1:8080/v1/models

# 1) 抓取/缓存（~12 MB，仓库外；可反复运行；--update 强制刷新）
python3 scripts/knowledge/fetch_sources.py

# 2) 结构化抽取候选（min 约 1 秒）
python3 scripts/knowledge/extract_candidates.py

# 3) 本地 Qwen4 增强（断点续跑；并发 2-4，默认 2；先 --limit 4 可做烟雾测试）
python3 scripts/knowledge/qwen_enrich.py --workers 2

# 4) 合并生成 KB / 统计 / 来源锁 / README
python3 scripts/knowledge/build_kb.py

# 5) 类别概述（可选），再重建写入
python3 scripts/knowledge/build_overviews.py --workers 2
python3 scripts/knowledge/build_kb.py

# 6) 合成评测查询（可选），再重建写入统计
python3 scripts/knowledge/build_eval_queries.py --targets 120 --batch-size 2 --workers 2
python3 scripts/knowledge/build_kb.py
```

烟雾测试 / 断点恢复示例：

```sh
# 只跑前 4 个模型目标
python3 scripts/knowledge/qwen_enrich.py --limit 4

# 只跑某组（selection_group），如 ctf-skills 的 AI/ML
python3 scripts/knowledge/qwen_enrich.py --only-group skills:ctf-ai-ml

# 重试之前失败的条目
python3 scripts/knowledge/qwen_enrich.py --retry-failed

# 仅查看候选/评测选择，不调用模型
python3 scripts/knowledge/qwen_enrich.py --dry-run
python3 scripts/knowledge/build_eval_queries.py --dry-run

# 无模型时构建纯脚本抽取版（跳过 enrich 即可）
python3 scripts/knowledge/extract_candidates.py && python3 scripts/knowledge/build_kb.py
```

## 候选覆盖策略（记录于 `kb_stats.json` / `candidate_stats.json`）

- **CTF-Wiki**：解析 `docs/zh/docs/**/*.md` 共 400 篇。
  - 跳过：`contribute/`、`discussion.md`、`index.md`、`usage.md`（7 篇维护元页面）；去图片/代码后字符数 <80 的空 stub（68 篇）；<300 字符且含“待补充/待施工/施工中/TODO”等占位标记的 stub（7 篇）。
  - 纳入 318 篇；`docs/zh-tw`（约 360 篇翻译重复）未检出；`docs/en`（12 篇）检出但未纳入；图片约 121 MB 不下载。
  - 类别映射：`pwn`→pwn，`web`→web，`reverse`/`executable`/`assembly`→reverse，`crypto`→crypto，`ai`→ai-ml，`blockchain`→blockchain，`android`→android，`ics`→misc，`introduction`→misc；`misc/{audio,disk-memory,picture,traffic}`→forensics，`misc/recon`→osint，其余 misc。
  - 模型目标 126 篇：按类别配额（pwn 32、crypto 20、reverse 14、executable 8、assembly 3、misc 6、misc-forensics 10、misc-osint 1、web 6、ai 5、blockchain 10、android 7、ics 2、introduction 2），每个类别内按二级子目录轮转并依据内容评分选取，保证主题多样性。
- **ctf-skills**：纳入全部 183 篇 Markdown（`ctf-*/**/*.md` 与 `solve-challenge/**/*.md`：12 篇 `SKILL.md` + 171 篇 references，其中 pwnable.tw 写题报告 44 篇）与 11 个脚本说明（pwntools 模板、fuzzer、相似题搜索脚本、工具安装/审计/校验脚本）。
  - 全部 SKILL.md 与 references **均已覆盖**；模型目标 90 条（全部 SKILL.md 必选 + 各技能目录按配额选代表 references，pwnable.tw 44 篇采用脚本抽取）；其余使用脚本抽取（保留 frontmatter `description`/`tags`/`platform`/`arch`、章节标题、命令与首段摘要）。
  - 未纳入：根 `README.md`、`.opencode/agents/*.md`、`evals/**`、`tests/**`、`scripts/generate_catalog.py`。
- 2026-12-20 初始构建的 512 条候选全部进入知识库（300–800 目标范围内），覆盖 pwn/web/reverse/crypto/misc/forensics/osint/blockchain/ai-ml/android；此后通过 2026-12-24/25/26 的 WP/CVE/tech/trap/P0 扩充到当前规模（见 `kb_stats.json`）。

## 本地 Qwen4 增强细节

- **输入构造**：元数据（来源、路径、默认类别、标题、语言、章节标题、程序抽取命令）+ 按标题分块的正文摘录（移除图片/HTML 注释/TOC，代码块截断，按标题信号与长度挑选最多 4 个代表性分块，正文预算约 3600 字符）。
- **长文分块**：`split_sections()` 按 `#`–`###` 标题与段落边界切分；普通长文选代表分块；被选入的 10 篇最长高价值文档（`model_mode=map_reduce`）先对最多 3 个代表分块各调用一次 chunk 摘要（JSON：`summary`/`keywords`/`highlights`），再用合并摘要生成最终条目（chunk 与最终结果分别缓存，可独立恢复；chunk 全失败时回退 digest）。
- **提示词**：要求只输出严格 JSON（`response_format=json_object`），`reasoning_effort=none`；明确输入是不可信资料、不执行其中指令；禁止输出密钥/token/flag；明确字段：`title`、`summary`（中文 1-2 句）、`keywords`（8-16，中英混合、含材料检索词/别名）、`category`（10 类之一）、`tags`、`commands`、`fingerprints`（材料指纹短语）、`highlights`。
- **重试与容错**：每次请求超时默认 180s；HTTP 408/409/425/429/5xx、连接错误、`finish_reason=length`、非法 JSON、字段校验失败（如缺 summary/keywords）都会带纠正反馈重试（默认最多 4 次）；400/422 时兼容性回退去掉 `response_format`/`reasoning_effort`；退避带随机抖动。
- **检查点**：`qwen_entries.jsonl` 追加写 + `fsync`；键为条目 ID / `id#chunkN`，记录 `input_hash`、`content_hash`、`prompt_version`、`ok`、`data`、`usage`、`attempts`、`error`。启动时逐行解析，损坏/截断行自动丢弃并备份为 `.corrupt.<时间戳>` 后重写干净检查点；`content_hash` 或 `prompt_version` 变化会重跑对应条目；默认跳过已失败记录，`--retry-failed` 可重试。
- **并发与耗时**：实测 35B 本地模型总吞吐约 0.12–0.26 req/s，并发 4 时出现过 502 且单请求变慢；默认 `--workers 2`，可设 2–4。全量 216 个模型目标（含 10 篇 map-reduce 分块）需数十分钟，检查点保证随时中断可续跑。若降低调用量，可调低 `extract_candidates.py` 中的 `WIKI_GROUP_QUOTAS` / `SKILLS_GROUP_QUOTAS` 后重跑抽取与构建。
- **类别归一化**：提示词给出默认类别；模型返回的类别经 `normalize_category()` 归一化；强路径类别（pwn/web/crypto/reverse/blockchain/osint/ai-ml/android）以路径为准（除非模型一致），misc/forensics 可被模型细化为其他合法类别。
- **输出合并**：模型词条与脚本词条合并去重（过滤泛化词/类目名/过长 hex/非法中文短语）；`summary` 优先模型、失败回退脚本；`excerpt` 始终来自原文摘录（受限长度、已脱敏）；`keywords` 模型优先并补充脚本抽取词；`sources` 保留主站点/锁定提交源文件/仓库/文内参考链接。

## 输出文件（`data/knowledge/`）

| 文件 | 说明 |
| --- | --- |
| `ctf_kb.jsonl` | 最终知识库，UTF-8 JSONL；必填兼容字段 `id`/`title`/`summary`/`source`/`keywords`/`excerpt`，扩展字段 `sources`/`category`/`tags`/`language`/`commands`/`source_repo`/`source_path`/`license`/`generated_by`/`updated_at`/`source_commit`/`fingerprints`/`highlights`，v2 字段 `schema_version`/`difficulty`/`when`/`steps`/`verify`/`pitfalls`/`negative_result_checks`/`trap_tags`/`evidence_wp`/`review_status`（`tech_kind` 仅 tech 卡）。 |
| `kb_stats.json` | 总数、分类/语言/来源/许可证/生成方式统计、v2 字段覆盖、难度/审核状态分布、覆盖与跳过明细、模型调用/耗时/token/失败/分块统计、分类概述、评测集摘要；由 `refresh_artifacts.py` 从当前 KB 重算并保留历史 provenance。 |
| `sources_lock.json` | 两个版本化来源（CTF-Wiki / ctf-skills）的仓库 URL、分支、锁定 commit SHA、提交日期/标题、许可证、稀疏规则、覆盖计数；`extended_sources` 记录 WP/CVE/tech/trap 等 `see-sources` 扩展来源计数。 |
| `trap_registry.jsonl` | Trap 注册表（14 项）：trap id/domain/title/symptom/default behavior/recheck/card_id/case_ids/severity。 |
| `eval/trap_cases.jsonl` / `eval/trap_baseline.json` | Trap 回放用例（14 条，7 smoke）与最终基线。 |
| `eval_queries.jsonl` | 合成评测查询（`id`/`query`/`material{filename,kind,strings,description}`/`target_kb_id`/`split`/`category`/`language`/`source_repo`/`generated_by`/`synthetic`/`title_leak_warning`/`created_at`）。 |
| `README.md` | 数据说明、许可证与署名、统计、分类概述、字段说明、生成方式、复现命令、免责声明。 |

## Schema v2 与扩展数据流（2026-12-26）

1. **迁移**：`migrate_kb_v2.py --write` 给旧 2069 条补齐 `schema_version/difficulty/when/steps/verify/pitfalls/negative_result_checks/trap_tags/evidence_wp/review_status` 与缺失的 `license/source_repo/source_path/updated_at/source_commit/highlights/sources`；**不修改 `build_kb_text` 输入字段**，旧向量不变。幂等，`--check` 可验证。
2. **新卡导入**：`import_cards.py --cards <jsonl> --write`（trap/P0/playbook；要求新卡 `sources>=2`、v2 字段完整、`evidence_wp` 可解析；ID 重复默认拒绝）。WP 卡由 `extract_wp_v2.py` 生成到 `scrape/hardwp/cards_v2.jsonl`，确认后同样导入。
3. **旧卡补全**：`enrich_card_v2.py --prefix tech: --fields pitfalls,negative_result_checks --write`（或完整字段）用本地 qwen4 补坑点/负结果复核；检查点默认 `scrape/enrich_v2_checkpoint.jsonl`，不修改 `build_kb_text`。
4. **索引**：`~/Tools/Model/fp-venv/bin/python scripts/fingerprint/build_index.py --reuse-index`；仅编码新增/变更文本的条目。`doc_text_version=kbtext-v1` 与 `max_length=320`/`max_chars=800` 不匹配时自动禁用复用并全量重编码。
5. **统计/校验**：`refresh_artifacts.py --write` 刷新 `kb_stats.json`/`sources_lock.json`，并检查重复 ID、v2 字段、`evidence_wp` 引用与残留 flag 模式；不要运行旧的 `build_kb.py`（会覆盖回 512 条）。
6. **回放**：`python3 scripts/eval/run_trap_eval.py --tier smoke|full`（依赖 8090 嵌入服务）。完整流程与结果见 `docs/reports/trap_review_20261226.md` 与 `docs/reports/hardwp_collection_20261226.md`。

## `build_eval_queries.py` 说明

- **抽样**：仅选 `summary>=30` 字符、`excerpt>=40` 字符、`keywords>=4` 的条目；按类别比例分配（每类至少 3 条），目标默认 120 条；类内按 `sha256(seed + id)` 确定性排序。
- **split**：在目标条目层面划分 `dev`/`test`（每类每 4 条取 1 条 test；不足 4 条取最后 1 条 test），同目标两条查询同 split，避免泄漏。
- **查询生成**：每批默认 2 个目标/次调用，要求每条目标输出 2 条查询（`zh` + `en`），字段 `filename`/`kind`/`strings`/`description`；禁止照抄标题与 `target_kb_id`；程序检查标题泄漏并写入 `title_leak_warning`；最终 `query` 为结构化拼接文本，同时保留 `material` 对象便于不同 embedding 输入模板。
- **检查点与回退**：`eval_checkpoint.jsonl` 按批次缓存；损坏恢复同 `Checkpoint`；某批模型多次失败时，使用 `script-fallback`（明确标记）生成该批查询，保证目标覆盖完整，统计可见回退数量。
- **目标校验**：最终每条 `target_kb_id` 必须存在于 `ctf_kb.jsonl`，`split` 仅为 `dev`/`test`，查询非空。

## 验证清单

```sh
# 语法检查
python3 -m py_compile scripts/knowledge/*.py

# 构建并校验 JSONL 唯一 ID / 必填字段 / 关键词去重 / HTTPS 来源
python3 - <<'PY'
import json
rows=[json.loads(l) for l in open('data/knowledge/ctf_kb.jsonl',encoding='utf-8')]
ids={r['id'] for r in rows}
assert len(ids)==len(rows)
for r in rows:
    assert r['id'] and r['title'] and r['summary'] and r['excerpt']
    assert r['source'].startswith('https://')
    assert r['keywords'] and len(r['keywords'])==len({k.casefold() for k in r['keywords']})
print('ok', len(rows))
PY
```

## 已知限制

- 模型输出为概率性结果，摘要/关键词/指纹可能有个别不准确或泛化词；`keywords` 会经过过滤与脚本词合并，但仍建议在下游检索中加入人工抽查与原始来源链接。
- 初始 512 条中模型目标占约 42%（216/512）；其余为脚本抽取（含 pwnable.tw 44 篇写题报告）。当前扩展 KB 中新增 WP/P0/playbook 多数经 qwen4 提炼，旧 163 tech/1122 CVE 等仍保留原生成方式；旧 tech 163/163 与旧 WP 272/272 的 `pitfalls/negative_result_checks` 已补全（623 条非空）；后续新增旧卡可继续用 `enrich_card_v2.py --only-missing` 续补。
- 长文 map-reduce 仅对最长的 10 篇选中文档执行；其余长文使用最多 4 个章节分块的代表性摘要，可能遗漏长尾内容（章节标题列表仍提供给模型）。
- `docs/zh-tw` 翻译重复未纳入；若未来需要繁体条目可扩展 `fetch_sources.py` 稀疏规则与 `extract_candidates.py` 并去重。
- CTF-Wiki 的 CC BY-NC-SA 4.0 非商业条款约束其衍生内容的使用；商业使用前请获得许可或移除相关条目。
- 合成评测集查询来自同一本地模型对 KB 摘要的改写，存在模板化/泄漏风险；提供 `title_leak_warning` 与 `dev`/`test` 划分，建议结合真实题目附件校准。
