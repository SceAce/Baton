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


# 待完成
- 现在需要修复的`工具层`和`指纹匹配层`
