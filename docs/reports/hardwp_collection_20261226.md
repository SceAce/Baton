# 2023–2026 高难 WP 收集与提炼记录

日期：2026-12-26｜数据目录：`scrape/hardwp/`（gitignored，不随仓库/Release 分发原始页面）｜最终 KB 见 `data/knowledge/ctf_kb.jsonl`

## 1. 目标

补齐 2023、2024 年 WP（此前 272 条 WP 全部为 2025/2026），并针对 2025/2026 高难缺口补一批；优先大赛难题/高级题/繁琐流程题，覆盖 web/pwn/reverse/crypto/misc/forensics/blockchain/osint/ai-ml/android 全方向；每张新 WP 卡带 `when/steps/verify/pitfalls/negative_result_checks/trap_tags/difficulty`。

## 2. 收集结果（最终冻结版）

- `scrape/hardwp/writeups.jsonl`：**350 条**（2023: 100 / 2024: 150 / 2025: 68 / 2026: 32；2023+2024=250）。
- `scrape/hardwp/pages/`：**350 个正文页**，总 3.16 MB，均值 9,461 B，中位 7,600 B，最小 554 B，最大 85,691 B；无空页/无“仅题目描述”页。
- `scrape/hardwp/pages_manifest.jsonl`：351 行（350 ok + 1 失败：N1CTF 2023 `h2o` raw 404）。
- 覆盖：**110 个赛事 / 38 个来源仓库**；`difficulty_hint` hard 220 / medium 130。
- 方向分布：

| 年份 | web | pwn | reverse | crypto | misc | forensics | android | blockchain | ai-ml | osint | 合计 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 2023 | 19 | 17 | 10 | 17 | 12 | 9 | 0 | 6 | 2 | 8 | 100 |
| 2024 | 19 | 21 | 26 | 27 | 15 | 12 | 3 | 13 | 4 | 10 | 150 |
| 2025 | 8 | 8 | 7 | 10 | 4 | 7 | 4 | 6 | 8 | 6 | 68 |
| 2026 | 7 | 6 | 3 | 4 | 3 | 4 | 0 | 1 | 3 | 1 | 32 |
| **合计** | **53** | **52** | **46** | **58** | **34** | **32** | **7** | **26** | **17** | **25** | **350** |

代表赛事：2023 Google CTF 10 / SekaiCTF 10 / GlacierCTF 10 / Hackergame 10 / HTB University 8 / N1CTF 6 / PlaidCTF 6；2024 强网杯 18+9、长城杯 11+3、HTB Business 9 / University 7、SECCON 7、SekaiCTF 7、GlacierCTF 7、Hackergame 8、Google CTF 4、HITCON 2、HXP 1、R3CTF 1、TFCCTF 2；2025 HTB 23、DASCTF 7、N1CTF 4、SekaiCTF 4、TSG 4、D-CTF 3、DownUnderCTF 3、HITCON/HKCERT/Kalmar/DEF CON 各 1；2026 NCTF 9、AWDT 7、RedX 5、DEF CON 3、CCCTF 2、TRX 2 等。

来源仓库（节选）：`google/google-ctf`(Apache-2.0)、`project-sekai-ctf/sekaictf-*`(AGPL-3.0)、`Nu1LCTF/n1ctf-*`、`hackthebox/*`、`LosFuzzys/GlacierCTF*`、`USTC-Hackergame/hackergame*`、`DeFiHackLabs/blazctf-2024`、`minaminao/ctf-blockchain`、`ilovezerotwo02/CTF-Writeup-WP`、`satoki/ctf_writeups`、`justcatthefish/ctf-writeups`、`rerrorctf/writeups`、`AvavaAYA/ctf-writeup-collection` 等；多数仓库未声明 LICENSE，统一在 KB 中标记 `license="see-sources"`，对外分发前需逐仓库确认。

## 3. 抓取与筛选

- 发现：CTF-Archives 2023/2024 仓库、官方赛事仓、团队/个人 WP 仓、博客长文（按章节拆分）；候选 1163 → 处理 1296 → 质量线 1061 → 同题去重 1038 → 精选 350。
- 质量线：跳过过短（92）、仅题目描述（32）、空页/纯链接/模板；OSINT 短答用 450B/prose 330 规则放行。
- 去重：同题保留主 WP；`wp_url` 唯一数 324（多题合集/博客拆分共用 URL，`notes` 标注“节选自 …”）。
- 失败：N1CTF 2023 `h2o` raw 404；早期 HTB University 2024 默认分支 master/main 误用已修正重抓。

## 4. 提炼（`scripts/knowledge/extract_wp_v2.py`）

- 输入：`scrape/hardwp/selected.jsonl`（按最终 350 页重建：161 条，2023 59 / 2024 65 / 2025 25 / 2026 12；hard 125 / medium 36；覆盖全部 10 方向）。
- 每页先对真实 flag/ticket/密钥模式脱敏，再送本地 qwen4（`qwen4-35b-a3b-gsq-rco-iq3_xxs`，OpenAI 兼容端点 `127.0.0.1:8080/v1`）；输出完整 v2 字段；真实 flag/token 在页面与输出两端脱敏；按 `page_file` 检查点断点续跑。
- 输出：`scrape/hardwp/cards_v2.jsonl`；本次因机器重启与 12:00 验收窗口提前收尾，完成 **28 张**（2023:5 / 2024:14 / 2025:7 / 2026:2；hard 16 / medium 12；reverse 6、pwn 5、forensics 5、web 4、crypto 2、misc 2、ai-ml 2、blockchain 2）；已通过 `import_cards.py` 追加导入 KB（ID 形如 `wp:{year}-{event}-{challenge}-{hash8}`），索引增量编码 28 项（26.3s）。剩余 153 页可随时续跑：`python3 scripts/knowledge/extract_wp_v2.py --max-tokens 6000 --max-chars 9000`（按 `page_file` 检查点续跑）。
- 失败/重试：长页面/长输出失败记录在 `scrape/hardwp/extract_v2_failures.jsonl`；`--max-chars 9000`、`--max-tokens 6000`，重试时缩短页面并提高输出预算（Tsayaki/go-to-jail 重试成功；局部页面仍失败可单独补跑）。
- 发布前须知：原始页面保留历史 flag/ticket（仅本地 `scrape/`，不提交/不上传）；KB 只保留脱敏后的卡片。

## 5. 缺口与后续

- 2023 Android 0 篇、2023 AI 仅 2 篇；2024 HITCON/HXP/R3CTF 偏少；2025 0CTF/RealWorld/HITCON 多题、PlaidCTF 2025 偏少；2025/26 OSINT 薄（6+1）；2026 Android 0。
- 后续 ROI：`blog.tanglee.top`、HITCON/0CTF 选手博客、PlaidCTF/Real World CTF 官方/团队仓、Hackergame 2025、DASCTF/羊城杯 2023 公众号；2026 等 Google/Sekai 发布后补。
- 复现：`scrape/hardwp/sources.md`、`fetch_log.md`、`stats.json`、`scripts/`；`scrape/` 已 gitignore，不随 Release 分发原始页面。
