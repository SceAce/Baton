# Baton 工作记录与复盘报告

本目录收录 2026-12-25/26 的评审/自审/会话复盘、Trap/P0/hardwp/CTF2 实测与卡片候选；**不包含真实 flag 或密钥**（敏感值已替换）。

| 文件 | 内容 |
|---|---|
| `session_1624df8a_analysis.md` | DASCTF 2026 冬季赛会话树的各层使用/效果分析（已脱敏） |
| `session_1e605836_analysis.md` | ThinkPHP 6.0.0RC4 会话的 Baton 利用分析 |
| `session_3c0f37cb_analysis.md` | 早前 PHP open_basedir/RCE 会话分析 |
| `qwen4_cards_review_20261225.md` | qwen4-35B 82 张技法卡生成与自审 |
| `gadget_cards_review_20261225.md` | Java/PHP gadget 链 28 张补充卡审查 |
| `card_pilot_20261225.md` | 首次 2 张技法卡试点记录 |
| `cards/qwen4_cards_all_20261225.json` | qwen4 82 张候选（已入 KB） |
| `cards/gadget_chain_cards_20261225.json` | 手工审校 28 张 gadget 链卡（已入 KB） |
| `trap_review_20261226.md` | Trap 防坑体系 D1–D3：7 张 trap 卡、14 trap 注册表、14 条六方向回放与基线 |
| `hardwp_collection_20261226.md` | 2023–2026 高难 WP 收集（350 页）与 161 条精选提炼（161 张 v2 卡）记录 |
| `kb_v2_alignment_20261226.md` | KB schema v2 迁移、候选字段透传、增量索引、验证与遗留项 |
| `cards/trap_cards_20261226.jsonl` | 手工审校 7 张 Trap 卡（已入 KB，`tech:trap-*`） |
| `cards/p0_specs_20261226.json` | 15 张 P0 技法卡 + 4 张组合 playbook 的人工大纲/来源/证据要求 |
| `cards/p0_cards_20261226.jsonl` | P0/playbook 卡片（qwen4 按大纲+证据生成，reviewed 后入 KB） |
| `ctf2_live_test_20261226.md` | CTF2 实测：ThinkPHP/iamthinking、BackupFile、Pwn/Reverse/Crypto/Misc/Forensics 与层问题 |
| `eval_2124_20261226.md` | old_eval 160 条在 **2257 最终 KB** 的回归评测（2124 为中间基线，对比 1957/2069） |
| `trap_retrieval_20261226.md` | 证据→症状 trap 补检索（`trap_candidates`/`trap_query`）设计与 2257 最终 KB 集成验证（2124 首轮留档） |
| `p1_improvements_20261226.md` | P1 轮次汇总：extra_args / pcap / dialogue / trap 补检索 / 评测 / P2 评估 |
| `ctf2_retest_20261226.md` | 最终 2257 + P1 修复 + 新观测层的真实 CTF2 复测（4 题，解出/提交 3 题） |
| `bugfix_20261227.md` | DSH 实测 bug 修复：`ida_headless` 参数、观察层输入/模板噪声、digest 脱敏、工具目录 `call_via` |
| `observer_ui_20261226.md` | 观测层 UI：会话创建时间排序/标题/tooltip、候选会话徽标、侧边栏 flag 徽标与 hover 小窗（133 tests） |
| `post_reboot_live_20261226.md` | 14:03 重启后 live 复验：48 tools、pcap/extra_args/strings/dialogue、2257 指纹 match/trap_candidates/peek |
| `p2_doc_text_v2_analysis_20261226.md` | P2 评估：v2 字段与 `build_kb_text`/`max_length` 的 token 匹配度（未改索引） |
| `cards/followup_ret2text_20261226.jsonl` | ret2text 补卡（`tech:pwn-ret2text`，已入 KB，reviewed） |

> 这些记录描述的是开发/评测过程；其中的 flag 为历史占位/已脱敏，不应用于任何实际题目。
