# DSH Baton Layers 安装与验收

本文件面向 **DSH 0.3.x**（当前验证版本 `0.3.0-rc.4`，Node 26）的 Baton Layers 插件
`dsh-baton-layers`。插件提供工具层、指纹/KB 层、搜索层、对话层、观察层、自动指纹缓存与 Web 控制面板。

- 仓库分支：`feat/dsh-baton-layers`（GitHub `SceAce/Baton`）
- 当前 Release：`v0.2.3-dsh-layers-kb2257`
- 当前 KB：**2257 条**（7 Trap + 161 张 2023–2026 WP + 19 P0/playbook + 1 ret2text；旧 tech 163/163、旧 WP 272/272 已补 pitfalls/negative；v2 字段全量对齐）
- 嵌入模型资产：沿用 `v0.1.0-state-v2-kb-v2` 的 `baton-embedding-0.6b-ctf-model.tar.zst`（未变更，不重复上传）

## 1. 一键安装

> 仓库现已为 public；安装器优先用 `gh release download`，未登录 `gh` 时回退 `curl` 直链并校验 `SHA256SUMS`。也可手动下载后用 `--kb-archive` / `--model-archive`。

```bash
git clone -b feat/dsh-baton-layers https://github.com/SceAce/Baton.git
cd Baton
./scripts/install-dsh-baton-layers.sh --profile web
```

脚本会：

1. `dsh plugin --profile <profile> add <repo>/dsh-plugins/baton-layers`，并确认 `--dump-config` 出现插件；
2. 若 `data/knowledge` 缺失则从 Release 下载 `baton-knowledge-data-v4.tar.zst`；已有旧 KB 时加 `--refresh-kb` 强制刷新（会覆盖本地 KB/索引/meta/README/stats/trap_registry/eval）；
3. 若 `models/fingerprint/qwen3-embedding-0.6b-ctf` 缺失则从
   `v0.1.0-state-v2-kb-v2` 下载 `baton-embedding-0.6b-ctf-model.tar.zst`；
4. 自动探测 `fp-venv`（`BATON_FP_PYTHON`、`~/Tools/Model/fp-venv`、`<repo>/.venv-fp` 等）；
   若没有且未加 `--skip-venv`，用 `uv` 建 `.venv-fp` 并安装 torch(cpu)/transformers/numpy；
5. 生成 `$DSH_HOME/config/baton-layers/config.toml`（`local_model` 模式，路径指向本 checkout）；
6. 生成 `tools.toml`：`scripts/install/configure_tools.py` 按本机实际存在的 CLI 自动发现 39 个候选工具（含 pcap_triage），
   并为 nmap/patchelf/seccomp-tools 生成参数/环境包装器；找不到的工具跳过；
7. 若 `127.0.0.1:8090` 没有健康服务则后台启动 `serve_embeddings.py` 并等待 `/health`；
8. 校验：profile 组合、KB/索引/meta 计数与哈希（`kb_sha256` + `index_sha256` + `doc_text_version=kbtext-v1` + `max_length=320` + `doc_text_max_chars=800` + `entry_doc_hashes` + `kb_stats.total_entries`）、tools.toml 解析、embedding `/health`、指纹 smoke（Java CC6 + Trap `www.zip/软404` 卡且带 v2 字段）、Trap 回放 smoke、插件单测（可 `--skip-tests`）。

常用参数：

```bash
./scripts/install-dsh-baton-layers.sh --profile web --skip-service --skip-tests
./scripts/install-dsh-baton-layers.sh --profile web --skip-model --skip-venv
./scripts/install-dsh-baton-layers.sh --check-only --profile web
./scripts/install-dsh-baton-layers.sh --profile web --refresh-kb
./scripts/install-dsh-baton-layers.sh --dry-run --profile web
```

已有 `config.toml` / `tools.toml` 默认**不覆盖**；需要重新生成时加 `--force-config`（自动留 `.bak-<时间>`）。

### 安装后必须重启 DSH

插件和各层是在 DSH 启动时加载的；安装/更新插件后需要重启 Web profile：

```bash
# 如果你正在用 Web GUI，请用你的启动方式重启；常见为：
dsh web --host <host> --port 3080
```

然后打开 Web UI 左侧 **Baton Layers** 面板。

## 2. Release 资产

| 资产 | 内容 | 用途 |
|---|---|---|
| `baton-source-v0.2.3-dsh-layers-kb2257.tar.gz` | 该 tag 对应 commit 的 tracked 源码（含 KB/embeddings/docs/installer） | 离线源码包 |
| `baton-dsh-plugin-v0.2.3.tar.gz` | `dsh-plugins/baton-layers/`（插件独立包） | 只更新插件 |
| `baton-knowledge-data-v4.tar.zst` | `ctf_kb.jsonl`、`embeddings.jsonl`、`embeddings.meta.json`、README/eval/sources/kb_stats/trap_registry/eval（trap 基线） | 恢复 2257 条 KB 与索引 |
| `baton-reports-and-cards-20261226.tar.gz` | `docs/reports/` 复盘、审查报告、Trap/P0/hardwp/CTF2 实测与卡片 | 审计/复盘/复用卡片 |
| `baton-embedding-0.6b-ctf-model.tar.zst`（`v0.1.0-state-v2-kb-v2`） | 合并后的 embedding 模型（~953 MB） | 指纹 `local_model` |
| `SHA256SUMS` | 资产校验和 | 下载后校验 |

模型、KB 与实验性报告**不直接进入 Git 历史**（或只保留必要的小体积 JSON），大体量/研究资产放 Release。
本机验证环境已有模型时无需下载；安装脚本会直接复用。

## 3. 各层配置要点

- `config.toml`：
  - `[fingerprint] mode = "local_model"`，`base_url = "http://127.0.0.1:8090/v1"`，
    `model = "baton-ctf-qwen3-embedding-0.6b"`，`kb_path/index_path` 指向本 checkout 的 `data/knowledge/*`；
  - `[embedding_service] enabled = true`，`script_path` / `python_path` 指向本 checkout；
  - `[guidance] enabled = true`；可选 `extra` 追加本机约定；
  - `[search]` 默认 `deepseek` + `DEEPSEEK_API_KEY`（没有 key 时该层为 `unconfigured`，不会伪造成功）；
  - `[dialogue]` 需要用户自己的模型/Key；可在面板「模型」页配置。
- `tools.toml`：由 `configure_tools.py` 生成；缺失的本地工具（例如未安装 IDA 时的 `ida_headless`）不会写入，但可稍后安装并用面板「工具」页添加；`baton_tool_run` 调用 `ida_headless` 时 `info/funcs/strings/imports/exports` 可省略 `target`（默认 `-`）、`format` 可省略（默认 `json`），`decompile/disasm/xrefs` 仍必填 `target`。
- 工具/观察层备注：`baton_tools_list` 的 `call_via` 标明 CLI 工具走 `baton_tool_run`、builtin 走 native；观察层会过滤输入模板噪声与 `ctf2_submit_flag` 入参，`baton_fingerprint_peek` 的 digest 已剥离附件元数据/原始目录列表/本地路径。
- **Trap 防坑协议 / v2 卡片**：`[guidance]` 包含 false-negative traps 协议；`baton_fingerprint_match` 候选返回 `when/steps/verify/pitfalls/negative_result_checks/commands/highlights/trap_tags/difficulty/tech_kind/evidence_wp/review_status`；`baton_tool_run` 在非零/超时/截断/Web scanner 空结果时返回 `hints`；`tech:trap-*` 卡与 `data/knowledge/eval/trap_cases.jsonl` 回放配套。
- **证据→症状 trap 补检索（P1）**：`[fingerprint] trap_supplement`（默认 `true`）/`trap_timeout_ms`（默认 8000）；证据型查询主候选不含 trap 卡时，`baton_fingerprint_match` 额外返回 `trap_candidates`（仅 `tech_kind=trap`，最多 3）与 `trap_query`，主 `candidates` 排序不变；auto `peek` 只用单次主检索、不返回 trap 字段。
- **受控 `extra_args` 与 pcap 分诊（P1）**：`baton_tool_run` 对 ffuf/gobuster/dirsearch/feroxbuster 开放 `input.extra_args`（白名单 flag/值，拒绝 shell 元字符）；新增只读 `pcap_triage`（`scripts/tools/pcap_triage.py`，overview/conversations/streams/dns/http/strings，tshark 缺失时纯 Python/Scapy）。**已有安装需 `--force-config`（或直接运行 `configure_tools.py`）才会写入新工具/新 prompt_usage；旧 `tools.toml` 不会被静默覆盖。**
- **dialogue `/v1` 归一化与 preflight（P1）**：legacy `[dialogue].base_url` 为根路径/无路径时自动补 `/v1`；安装器 `--check-only` 会 GET `<normalized>/models`（5s、不打印 key/响应体；200 OK、401/403/超时 WARN 不阻断；`--skip-dialogue-preflight` 可跳过）。
- 本地嵌入服务：面板「指纹 → 本地嵌入服务」可启动/停止；Web profile 加载插件时，若 `fingerprint.mode = "local_model"`、
  `embedding_service.enabled/auto_start = true` 且 `fingerprint.base_url` 指向与 `embedding_service.host/port` 一致的
  loopback 地址，插件会在后台自动 `ensureStarted`（已有健康服务时 no-op，不接管外部进程；失败写面板状态）。
  也可在面板关闭 `auto_start`，或重跑安装脚本（脚本会先探测已有健康服务，避免重复拉起）。

## 4. 给其他 Agent 的安装/验收提示词

把下面整段交给另一个 Agent（它需要能读写本机文件、执行命令并有 GitHub 访问权限）：

```text
你是我的 DSH + Baton Layers 安装与验收 Agent。请在这台机器上安装并启动 DSH 的 Baton Layers
（Baton boot / 各层）并实际验证可用性。完成后用中文汇报，不能只写"应该可用"。

硬约束：
- 修改前备份 ~/.dsh/config/baton-layers 与 profile 配置；不要删除我的现有会话、模型配置或密钥。
- 绝不输出、上传或写入 API key、真实 flag、session 日志；密钥只走环境变量或面板写操作。
- 不能验证的项要标 unconfigured/failed，并说明原因；不要伪造成功或截断日志。

仓库与版本：
- 仓库：SceAce/Baton，分支 feat/dsh-baton-layers。
  若本机已有可用 checkout 就使用它；否则 clone 到合适目录（需要 GitHub 访问权限）。
- Release：v0.2.3-dsh-layers-kb2257；模型资产在 v0.1.0-state-v2-kb-v2。
- 先阅读：README.md、docs/DSH_BATON_LAYERS_INSTALL.md、dsh-plugins/baton-layers/README.md。

执行步骤：
1. 环境检查：记录 dsh 版本、node/pnpm/python3/uv/gh auth、当前 profile、现有 ~/.dsh 状态；
   确认 8090/3080 端口占用，不要杀掉不是本任务启动的服务。
2. 运行 ./scripts/install-dsh-baton-layers.sh --profile <profile>（默认 web）。
   若缺模型或 KB 且无 GitHub 权限，停下来告诉我需要哪些资产/凭据；不要编造安装结果。
3. 配置并启动（boot）：确认 profile 加载 dsh-baton-layers；确认 $DSH_HOME/config/baton-layers/config.toml
   的 kb/index/model/embedding_service 正确；确认 tools.toml 只包含本机真实存在的工具；
   没有的工具用 configure_tools.py 重新发现或明确列出缺失，不要伪造可用。
4. 重启 DSH 并用新 session 实际调用工具验证（至少包含）：
   - baton_fingerprint_status：entries 应为 2257（并含 trap/v2 字段）；
   - baton_fingerprint_match：用 "Java 反序列化 CommonsCollections6 TiedMapEntry LazyMap HashSet" 验证 top 候选；
   - baton_tools_list：读取工具数量/warnings；
   - baton_tool_run：用一个无害 scratch 文件调用 file/checksec 或对应工具，确认 exit_code=0；
   - baton_fingerprint_peek（如可用）；
   - 若已配置搜索/对话 key：分别调用 baton_search / baton_dialogue_ask；未配置则报告 unconfigured。
   - 如 Web UI 可用：打开 Baton Layers 面板检查总览/指纹/工具/搜索/对话/观察各页。
5. 若发现启动失败（例如 8090 未自动拉起、插件未加载、工具路径失效），做最小修复并复验；
   不要修改与本任务无关的配置；把无法解决的问题列成清单。
6. 汇报：安装版本与路径、各层状态表（OK/unconfigured/fail）、工具数量与缺失列表、KB 条数、
   模型与 embedding 健康状态、剩余待办、以及我接下来在 Web UI 要做的 1-2 步操作。
```

## 5. 验收清单

- [ ] `dsh --profile <p> --dump-config` 含 `dsh-baton-layers`
- [ ] `baton_fingerprint_status` → entries 与 `embeddings.meta.json` 的 `count` 一致；KB/index/meta 哈希与 `doc_text_version` 校验通过
- [ ] `baton_fingerprint_match` 对 Java/PHP gadget 查询返回对应 `tech:*` 卡；对 `fuzz 扫不到 www.zip 备份 软404` 返回 `tech:trap-web-backup-source-recon` 且带 `steps/pitfalls/negative_result_checks/commands`
- [ ] `baton_tools_list` 能列出本机工具；`baton_tool_run` 执行成功（checksec/file 等）；失败/截断时返回 `hints`
- [ ] `baton_tool_run` 对 ffuf/gobuster 传入受控 `extra_args`（如 `["-ac","-e",".zip,.bak"]` / `["--exclude-length","28","-x","zip,bak"]`）能正确渲染；白名单外 flag/含 shell 元字符被拒绝；`pcap_triage` 对样例 pcap 的 overview 正常
- [ ] `baton_fingerprint_match` 证据型查询（主候选无 trap 时）返回 `trap_candidates`/`trap_query`；`baton_fingerprint_peek` 不触发补检索
- [ ] `python3 scripts/eval/run_trap_eval.py --tier smoke` 通过（7/7）
- [ ] `baton_fingerprint_peek` 返回 digest 缓存；`baton_kb_resolve_reference` 不回归
- [ ] `baton_search`、`baton_dialogue_ask` 已配置则成功；未配置明确 `unconfigured`
- [ ] `baton_fingerprint_peek` 返回缓存（后台预热的 digest 缓存）或至少正常返回
- [ ] 8090 `/health` 正常；重启后若失效，面板可启动
- [ ] 观察层能显示候选；不自动提交
- [ ] 观察层会话按创建时间排序并显示标题；候选带会话短 ID/tooltip
- [ ] DSH 侧边栏会话行出现 `⚑ N` 徽标；悬停会话行的小窗直接显示待确认 flag，并可跳到观察层
- [ ] 插件单测 `cd dsh-plugins/baton-layers && node --test test/*.test.ts` 通过
- [ ] 安装器 `--check-only` 的 dialogue preflight 为 OK（配置了 dialogue key 时）或明确 WARN/SKIP

## 6. 常见问题

- **release 下载失败**：仓库为 public，安装器优先 `gh`，失败时用 `curl` 直链；也可手动下载资产并用
  `--kb-archive/--model-archive` 指向本地文件；已有旧 KB 时用 `--refresh-kb` 更新。
- **重启后 8090 没起**：确认 `[embedding_service]` 的 `enabled = true`、`auto_start = true`，且
  `[fingerprint] base_url` 的 host/port 与 `embedding_service.host/port` 一致（默认 `http://127.0.0.1:8090/v1`）；
  自动启动失败时到面板「指纹 → 本地嵌入服务」查看 error/log_tail 并手动启动，或执行
  `nohup <fp-python> scripts/fingerprint/serve_embeddings.py ...`。安装脚本会先探测，避免重复拉起。
- **指纹 match 报 “无法连接嵌入服务”**：先看 8090；再确认 `config.toml` 的 base_url/model 与
  `embeddings.meta.json` 的 model 一致。
- **工具 `available: false`**：路径是绝对路径且被执行器清理 HOME/PATH；用 `configure_tools.py`
  自动生成包装器，或在面板工具页编辑 `path`。
- **已有安装看不到 `pcap_triage` / 新 `prompt_usage`**：安装器默认保留旧 `tools.toml`；用 `--force-config` 重装（先备份）或直接运行 `configure_tools.py --catalog scripts/install/tools_catalog.json --output ~/.dsh/config/baton-layers/tools.toml --wrappers-dir ~/.dsh/config/baton-layers/wrappers`，然后重启 DSH。
- **pcapng 解析失败**：`pcap_triage` 的 classic pcap 走纯 Python；pcapng 需要本机 `scapy`，缺失时先 `tcpdump -r x.pcapng -w x.pcap` 或改用 Python 环境安装 scapy；工具不会修改原文件。
- **没有模型/显存**：模型约 1.2 GB safetensors（CPU 推理可用，加载需十几秒）；可先 `--skip-model` 安装插件，
  再用其他机器/面板补模型。
