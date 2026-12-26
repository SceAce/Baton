# OverView

一个CTF-Agent项目，本质上以量取胜，高度中心化.
![Baton设计图](./doc/img/Baton-v1.png)

核心模块:

| 模块 | 定位 | 核心职责 |
|---|---|---|
| **Workflow** | 主决策层 | 与人类交互，维护全局认知，综合分析信息，统一分配任务 |
| **Probe** | 探测层 | 获取原始物料的基础属性及环境信息，生成初始指纹 |
| **Fingerprint** | 指纹匹配层 | 使用已训练的 0.xB 小模型，模糊匹配本地知识库，返回候选结果 |
| **Search** | 搜索层 | 检索公开网络资料，整理相关内容并保留原始来源 |
| **Dialogue** | 对话层 | 使用小模型整理已有信息，向高推理模型咨询并获取建议 |
| **Executor** | 执行层 | 在独立工作空间中并发执行任务，上报已知、未知、卡点及快照 |
| **Observer** | 观察层 | 独立收集日志、展示实时进度，发现疑似 Flag 时直接通知人类 |
| **ToolsManager** | 工具层 | 接管 Agent 的工具，强制 AI 使用高级工具以提高效率 |

交互流程:

``` mermaid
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

参考连接[gpt的原始对话](https://chatgpt.com/share/6b266353-d0e8-83ee-a813-102728d17aa9)

# DSH Baton Layers（快速开始）

Baton 的 DSH 插件版：工具层、指纹/KB 层、搜索层、对话层、观察层、自动指纹缓存与 Web 控制面板。
详细安装/验收见 [docs/DSH_BATON_LAYERS_INSTALL.md](./docs/DSH_BATON_LAYERS_INSTALL.md)，
插件说明见 [dsh-plugins/baton-layers/README.md](./dsh-plugins/baton-layers/README.md)。

- 当前分支：`feat/dsh-baton-layers`
- 当前 Release：`v0.2.3-dsh-layers-kb2257`（源码、插件包、KB/索引 2257 条、复盘与卡片包；观测层会话队列/侧边栏 flag 小窗 + P1 工具/检索 + 全量 WP/旧卡补全）
- 模型资产：`baton-embedding-0.6b-ctf-model.tar.zst` 沿用 `v0.1.0-state-v2-kb-v2`（约 953 MB）
- 工具自动发现：`scripts/install/configure_tools.py` + `scripts/install/tools_catalog.json`
- 插件单测：`cd dsh-plugins/baton-layers && node --test test/*.test.ts`（当前 **133 tests**）
- 真实 CTF2 复测（v0.2.3）：4 题（Web/Pwn/Reverse/Forensics），解出并提交 3 题（均 accepted），`voip` 完成 pcap/RTP 分诊未解出；详见 `docs/reports/ctf2_retest_20261226.md`。
- 观测层 UI（v0.2.3）：会话按创建时间排序并显示 DSH 标题；候选 flag 带 `#会话短ID` 悬停显示标题；DSH 侧边栏会话行显示 `⚑ N` 徽标，悬停会话行的小窗直接列出待确认 flag（`在观察层查看 →`）。
- P1 轮次：`baton_tool_run` 受控 `extra_args`（ffuf/gobuster/dirsearch/feroxbuster）、只读 `pcap_triage`、dialogue base_url 自动补 `/v1` + 安装器 preflight、证据→症状 `trap_candidates`/`trap_query`；详见 `docs/reports/p1_improvements_20261226.md`

## 一键安装

需要：Linux、`dsh` 0.3.x、Node ≥ 26、`pnpm`、`python3`；Release 为 public；安装器优先 `gh release download`，无 gh 登录时回退 `curl` 直链并校验 `SHA256SUMS`（也可手动下载后用 `--kb-archive` / `--model-archive`）。

```bash
git clone -b feat/dsh-baton-layers https://github.com/SceAce/Baton.git
cd Baton
./scripts/install-dsh-baton-layers.sh --profile web
```

脚本会安装插件、生成 `$DSH_HOME/config/baton-layers/{config,tools}.toml`、补齐 KB/模型（缺失时）、
自动发现本机 CLI 工具、启动 8090 嵌入服务，并校验 profile/KB/工具/指纹 smoke。安装后**重启 DSH**
并打开 Web UI 左侧 **Baton Layers**。只检查已有安装：

```bash
./scripts/install-dsh-baton-layers.sh --check-only --profile web
```

## 让其他 Agent 自动安装与验收（复制整段提示词）

```text
你是我的 DSH + Baton Layers 安装与验收 Agent。请在这台机器上配置并启动（boot）DSH 的 Baton Layers，
把知识库/模型、工具层和各个层都装好，并实际验证可用性；最后引导我完成安装和配置。不能用"应该可用"代替实测。

硬约束：
- 修改前备份 ~/.dsh/config/baton-layers 与 profile 配置；不要删除现有会话、模型或密钥。
- 绝不输出/上传 API key、真实 flag、session 日志；密钥只走环境变量或面板写操作。
- 不能验证的项标 unconfigured/failed 并说明原因，不伪造成功；不杀不是本任务启动的服务。

仓库与版本：
- 仓库 SceAce/Baton，分支 feat/dsh-baton-layers（已有可用 checkout 就用它，否则 clone）。
- Release：v0.2.3-dsh-layers-kb2257；模型资产在 v0.1.0-state-v2-kb-v2。
- 先读 README.md、docs/DSH_BATON_LAYERS_INSTALL.md、dsh-plugins/baton-layers/README.md。

步骤：
1. 环境检查：dsh/node/pnpm/python3/uv/gh auth、当前 profile、~/.dsh 现状、8090/3080 占用。
2. 运行 ./scripts/install-dsh-baton-layers.sh --profile <profile>（默认 web）。缺模型/KB 且无 GitHub
   权限时停下来问我需要哪些资产；需要建 fp-venv 时按脚本提示或 uv 方案处理。
3. 配置：确认 profile 加载 dsh-baton-layers；检查 $DSH_HOME/config/baton-layers/config.toml 的
   kb/index/model/embedding_service；用 configure_tools.py 生成/修正 tools.toml，只保留本机真实存在的工具，
   缺失的列清单；搜索/对话 key 未配置则明确标 unconfigured。
4. 重启 DSH，并在新 session 实际调用验证：
   baton_fingerprint_status（应 entries=2257；含 7 张 trap + 161 WP + 19 P0/playbook + 1 ret2text 与 v2 字段）；
   baton_fingerprint_match（例如 "Java 反序列化 CommonsCollections6 TiedMapEntry LazyMap HashSet"；证据查询看 trap_candidates/trap_query；对 2257 用 fuzz 扫不到 www.zip 备份 软404 应 top1 trap-web）；
   baton_tools_list；baton_tool_run（无害 scratch 文件调用 file/checksec 等，exit_code=0；pcap_triage overview；受控 extra_args）；
   baton_fingerprint_peek（如可用）；baton_search / baton_dialogue_ask（仅已配置时）。
   如 Web UI 可用，打开 Baton Layers 面板检查总览/指纹/工具/搜索/对话/观察各页。
5. 启动失败时做最小修复并复验（例如 8090 未拉起、路径失效），保留无关配置；无法解决的问题列清单。
6. 汇报：安装版本/路径、各层状态表（OK/unconfigured/fail）、工具计数与缺失、KB 条数、模型/embedding
   健康状态、剩余待办，以及我接下来在 Web UI 要做的 1-2 步。
```

## 复盘与卡片资产

- `docs/reports/`：会话分析、qwen4 卡片审查、gadget 链审查与候选 JSON（已脱敏，不含真实 flag）
- Release 资产：`baton-source-v0.2.3-dsh-layers-kb2257.tar.gz`、`baton-dsh-plugin-v0.2.3.tar.gz`、`baton-knowledge-data-v4.tar.zst`、
  `baton-reports-and-cards-20261226.tar.gz`、`SHA256SUMS`；模型复用 `v0.1.0-state-v2-kb-v2`

# BUILD

编译启动相关:

``` shell
# 在仓库根目录执行：
# 调试构建
cargo build

# 发布构建
cargo build --release

# 生成的可执行文件分别是 target/debug/baton 和 target/release/baton。
# 工程检查与测试：

cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test

# 启动
# 1. M1 离线演示（Mock 模型 + 临时数据目录，自动退出）

cargo run -- --demo

# 2. 离线 Mock 服务（真实 HTTP/SSE/WebUI，不访问模型网络）

cargo run -- --mock --bind 127.0.0.1:8787 --data-dir ./baton-data

# 启动后打开 http://127.0.0.1:8787/。
# 3. 真实模式（使用 TOML 配置 / 环境变量）

cargo run -- --bind 127.0.0.1:8787 --data-dir ./baton-data
```

``` robots.txt

┌───────────────────┬──────────────────────────────────────────────┐
│       参数        │                     说明                     │
├───────────────────┼──────────────────────────────────────────────┤
│ --bind <addr>     │ 监听地址，默认 127.0.0.1:8787                │
├───────────────────┼──────────────────────────────────────────────┤
│ --data-dir <path> │ 数据目录，默认 ./baton-data                  │
├───────────────────┼──────────────────────────────────────────────┤
│ --config <path>   │ 主配置文件，默认 ~/.config/baton/config.toml │
├───────────────────┼──────────────────────────────────────────────┤
│ --mock            │ 显式启用 Mock 主决策模型                     │
├───────────────────┼──────────────────────────────────────────────┤
│ --demo            │ 运行 M1 离线演示后退出                       │
├───────────────────┼──────────────────────────────────────────────┤
│ --acceptance      │ 运行完整验收（M2 与 EC 用例）后退出          │
└───────────────────┴──────────────────────────────────────────────┘

```

# CONFIGURE

工具层配置在 `~/.config/baton/tools.toml`、`~/.config/baton/ssh_hosts.toml`

将下面的 prompt 提供给 Agent，可以一键配置工具<br>
`阅读 http://127.0.0.1:8787/api/tools/agent-guide 文档，获取本机（或远程主机 <host>）上所有可用的安全/CTF CLI 工具和 MCP 配置并添加到 Baton 中。`


# 说明
- Rust 版 `src/` 为 Baton V1 实现；DSH Baton Layers 为独立 TypeScript 插件（见 `dsh-plugins/baton-layers/`）。
- 工具层和指纹层已在 DSH 插件分支完成移植与验证；Rust 侧仍保留 V1 代码与既有测试。
