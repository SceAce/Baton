# OverView

一个CTF项目，本质上以量取胜，高度中心化，

baton-V1版设计图:

``` mermaid
flowchart TD
    H["Human<br/>人类"]
    W["Workflow<br/>主决策层"]

    H <-->|物料 / 指令 / 反馈| W

    subgraph Perception["感知层 Probe"]
        A["附件基础信息"]
        B["交互环境信息"]
    end

    subgraph Knowledge["知识层"]
        F["Fingerprint<br/>指纹表示"]
        S["Search<br/>小模型匹配"]
        K[("Knowledge Base<br/>知识库")]
        F --> S
        S <--> K
    end

    subgraph Dialogue["对话层 Dialogue"]
        D["高推理模型"]
        C["观点整理"]
        D --> C
    end

    subgraph Execution["执行层 Executor"]
        E1["Worker 01"]
        E2["Worker 02"]
        E3["Worker N"]
    end

    W --> Perception
    Perception --> F
    S --> W

    W <--> Dialogue
    C --> F

    W --> Execution
    Execution -->|已知 / 未知 / 卡点| W

    ST[("Snapshot<br/>状态快照")]
    Execution --> ST
    W <--> ST

    O["Observer<br/>独立观察者"]
    L[("Event Log<br/>事件日志")]

    W -.-> L
    Execution -.-> L
    Perception -.-> L
    Dialogue -.-> L
    L --> O
    O ==>|实时进度 / 候选 Flag| H

    style W fill:#5865db,color:#fff
    style O fill:#e9ab45,color:#111
    style H fill:#43a477,color:#fff
    style ST fill:#8e68bf,color:#fff
```

需要解决这么些问题:
1. 如何让大量执行 Agent 并发工作。
2. 如何隔离不同 Agent 的操作环境。
3. 如何保存每一次尝试的有效信息。
4. 如何让主决策层以最低的认知成本掌握全局。
5. 如何快速放弃无效方向，并将资源重新分配给有价值的方向。


应该借鉴操作系统的进程调度、消息队列和任务树

``` mermaid
flowchart TD
    M["主决策层"]
    Q["任务优先队列"]
    R["结果队列"]
    K["全局知识表"]
    S["快照仓库"]

    M -->|批量下发| Q
    Q --> W1["Worker 1"]
    Q --> W2["Worker 2"]
    Q --> W3["Worker 3"]
    Q --> W4["Worker N"]

    W1 --> R
    W2 --> R
    W3 --> R
    W4 --> R

    W1 -.-> S
    W2 -.-> S
    W3 -.-> S
    W4 -.-> S

    R -->|去重与聚合| M
    M <-->|读写| K
    M -->|按需恢复| S

```

主要结构，从而不维护表，

| 数据结构 | 职责 |
|---|---|
| Task Tree | 记录任务的派生与探索历史 |
| Priority Queue | 管理等待执行的任务 |
| Event Queue | 接收、聚合执行结果 |
| Snapshot Store | 保存可恢复的局部状态 |


参考连接[gpt的原始对话](https://chatgpt.com/share/6b266353-d0e8-83ee-a813-102728d17aa9)
