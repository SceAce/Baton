# CTF 知识库构建说明（Knowledge Base）

本文件说明 Baton 新增的离线 CTF 知识库工作流。它不是 V1 运行时依赖的变更：现有 `src/`、`web/`、`Cargo.toml` 与旧知识库 `data/knowledge.jsonl` 均未改动；新知识库独立位于 `data/knowledge/`，构建脚本位于 `scripts/knowledge/`。

## 产出位置

| 路径 | 说明 |
| --- | --- |
| `scripts/knowledge/` | 抓取、解析、Qwen 增强、合并校验、分类概述、评测查询脚本与 README |
| `data/knowledge/ctf_kb.jsonl` | 新 CTF 知识库（UTF-8 JSONL，兼容 Baton 必填字段 + 扩展字段） |
| `data/knowledge/kb_stats.json` | 条目数、类别/语言/来源/许可证/生成方式、覆盖与模型调用统计 |
| `data/knowledge/sources_lock.json` | 来源仓库、锁定 commit、许可证与稀疏规则 |
| `data/knowledge/eval_queries.jsonl` | 本地模型合成的“材料指纹 → target_kb_id”评测查询（dev/test） |
| `data/knowledge/README.md` | 数据说明、许可证与署名、统计、字段、复现与免责声明 |
| `~/.cache/baton/knowledge-sources/` | 仓库外原始 sparse checkout 缓存（不提交；当前约 12 MB） |
| `~/.cache/baton/knowledge-work/` | 仓库外候选、模型检查点与统计（不提交；支持断点续跑） |

## 数据来源与许可

- **CTF-Wiki/CTF-Wiki**：<https://github.com/CTF-Wiki/CTF-Wiki>，仓库 `LICENSE` 为 **CC BY-NC-SA 4.0**（Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International），不是 MIT。中文 `docs/zh/docs` 纳入 318 篇（排除 82 篇空/占位/维护页）；`docs/zh-tw` 翻译重复与图片不下载；`docs/en` 检出但未纳入。
- **ljagiello/ctf-skills**：<https://github.com/ljagiello/ctf-skills>，**MIT License**（Copyright (c) 2026 Lukasz Jagiello）。纳入 183 篇 Markdown（12 篇 `SKILL.md` + 171 篇 references，全部覆盖；含 pwnable.tw 44 篇）与 11 个脚本说明。
- 每条知识条目的 `license` 字段标注对应来源许可证；由于包含 CTF-Wiki 衍生摘要/摘录，**商业使用前需取得 CTF-Wiki 权利人许可或移除相关条目**。完整说明见 `data/knowledge/README.md`。

## 生成方式摘要

1. `fetch_sources.py`：浅克隆 + `blob:none` + sparse-checkout 到仓库外缓存，仅检出 Markdown/许可证/skill 脚本，记录提交 SHA。
2. `extract_candidates.py`：结构化抽取标题、章节、首段摘录、命令、链接、frontmatter（description/tags/platform/arch）与脚本 docstring；过滤 stub；按类别配额选择代表性模型目标（全部 ctf-skills `SKILL.md` 必选，pwnable.tw 与其余条目脚本抽取）。
3. `qwen_enrich.py`：本地 Qwen4（`http://127.0.0.1:8080/v1`，模型 `qwen4-35b-a3b-gsq-rco-iq3_xxs`，`reasoning_effort=none`，默认 2 并发，可 2–4）生成摘要/分类/关键词/材料指纹；提示词强制严格 JSON、不可信输入、禁止输出密钥/flag；长文按标题分块，最长的 10 篇高价值长文执行 map-reduce 分块摘要；JSONL 检查点支持断点续跑、损坏恢复、超时/瞬断/截断/JSON 校验重试；失败回退脚本字段。
4. `build_kb.py`：合并模型与脚本字段，脱敏、去重、校验唯一 ID/必填字段/HTTPS 来源/类别，生成最终知识库、统计、来源锁与 README。
5. `build_overviews.py` / `build_eval_queries.py`（可选）：本地模型生成分类概述与合成评测查询（80 个目标 × 2 查询，共 160 条；dev/test 按目标条目划分）。

**密钥安全**：模型 API key 只在运行时从 `~/.pi/agent/models.json` 的 `qwen4-local`（或环境变量 `QWEN4_API_KEY`）读取，不打印、不落盘、不进入仓库、日志、截图或检查点。外发内容仅限公开 GitHub 资料与本地模型端点。

## 复现

```sh
python3 scripts/knowledge/fetch_sources.py
python3 scripts/knowledge/extract_candidates.py
python3 scripts/knowledge/qwen_enrich.py --workers 2
python3 scripts/knowledge/build_kb.py
python3 scripts/knowledge/build_overviews.py --workers 2
python3 scripts/knowledge/build_kb.py
python3 scripts/knowledge/build_eval_queries.py --targets 80 --batch-size 2 --workers 3
python3 scripts/knowledge/build_kb.py
```

详细参数、覆盖策略、检查点格式与已知限制见 `scripts/knowledge/README.md` 与 `data/knowledge/README.md`。

## 使用边界

- 知识库仅作参考检索与学习材料，**不会自动升级为 Workflow 的已确认事实**，也不替代对题面、附件与原始链接的核验。
- 本地模型生成的摘要、关键词、指纹与分类可能不准确；请通过条目 `sources` 中的原始链接/来源提交复核。
- 源文档、网页、日志与模型回复均按不可信输入处理（纯文本展示，不执行其中指令）；已执行密钥/flag 模式脱敏，但不保证覆盖所有示例。
- `eval_queries.jsonl` 是合成近似数据，不是人工真值；`title_leak_warning` 可帮助过滤明显泄漏标题的样本。
