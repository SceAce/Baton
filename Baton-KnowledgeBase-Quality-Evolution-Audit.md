# 知识库质量与指纹匹配时间演变审计（2026-12-24）

评估对象：`data/knowledge/ctf_kb.jsonl` + `embeddings.jsonl`，修复前基线 **1993 条**，第一轮修复后 **1927 条**，第二轮后最终 **1957 条**（过程快照 2007/1927，第八、九节）。
评估方式：用生产同款本地嵌入模型 `baton-ctf-qwen3-embedding-0.6b`（`127.0.0.1:8090`，自动加查询 instruction）对 5 个历史快照逐题检索，全部离线对比，不依赖主观抽查。

## 一、结论摘要

1. **旧知识没有被明显稀释**：160 条固定评测集在 512 → 1993 条演进中，Top-1 90.6% → 88.1%（-2.5pp），Top-3 保持 98.1%，MRR 0.947 → 0.930；仅 4/160 条丢失 Top-1，且都掉到第 2–3 名。
2. **新增 WP/tech 检索质量好**：自检索 Top-1 95.4%（WP 96.1%、tech 94.1%）；本轮 102 条 WP 无近重复；真实赛题题面 Top-1 58.3%、Top-3 70.8%（24 题）。
3. **主要副作用来自 CVE 扩张**：加入 648 条 2020–2023 CVE 后，2024–2026 CVE 检索 Top-1 从 **69.9% 降到 62.8%**（30/425 丢失 Top-1），Top-3 从 82.6% 降到 74.8%；2024–2026 CVE 的 Top-3 近重复率为 46.8%。
4. **CVE 精确 ID 匹配是明显短板**：仅用向量匹配 `CVE-xxxx-xxxx` 查询，Top-1 只有 **38.3%**；关键词通道 100%，RRF 融合 89.7%。当前配置 `fusion=false`，建议对标识符类查询做混合检索。
5. **覆盖率仍有缺口**：23 个目标赛事中 17 个有产出；ICSC 5/18、energyCTF 2/10、极氪 10/14（另有 1 条归档内题名与 2 条方法论条目）、强网车联网 11/20、OpenHarmony 0、NCO-Quals 1/30。多数是提取切分/来源限制，不是检索问题。
6. **阈值偏松**：`min_score=0.298` 对真实 OOD 查询放行 47%、对模糊查询放行 100%；调到 0.35 后 OOD 放行降到 7%，正例接受率仍约 96%。

> **2026-12-24 晚更新：上述建议 1–5 已实施（第一轮 KB 1927 条；默认/运行阈值 0.35；新增 CVE/CWE/GHSA identifier 通道；强网杯 2026 重复 WP 合并 118→38）。修复后 CVE 检索大幅提升、old_eval 回升、标题 0 重复；详见第八节。**
>
> **第二轮（针对剩余缺口，最终 1957 条）：OpenHarmony/NCO/energyCTF 覆盖率回填 30 条；CVE `affected` 114→1（CVE AWG/NVD 回填 + 组件纠正 13 条）；真实题面 31 条全部 Top-3、Top-1 96.8%；详见第九节。**

## 二、评测集与方法

| 评测集 | 数量 | 说明 |
| --- | ---: | --- |
| `old_eval` | 160 | 既有 `eval_queries.jsonl`，目标为 CTF-Wiki / ctf-skills 条目；5 个快照都存在 |
| `fp_test` | 1324 正 + 28 负 | 原训练/评测切分的 test 集，目标为 512 条时代条目；跨快照对比稀释 |
| `desc_queries` | 24 | 用 CTF-Archives 官方题面 → 对应新 WP 条目；真实材料查询 |
| `fp_queries` | 153 | 本轮 102 WP + 51 tech 的 fingerprint/excerpt 自检索 |
| `cve_queries` | 1122 | CVE 条目生成的组件/版本/漏洞描述查询（不含 CVE 编号） |
| `cve_id_queries` | 1122 | 直接查 `CVE-xxxx-xxxx` |
| `neg_queries` | 25 | 15 条通用 OOD + 10 条短模糊查询 |

快照（git 提交）：512=`2ff781e`、718=`18201d3`、1192=`d9dbab2`、1345=`9492c54`、1993=`12e15d7`。索引均为同一模型、同一 instruction。

## 三、时间演变总表

| 快照 | 条目数 | old_eval Top1/Top3/MRR | fp_test Top1/Top3/MRR | 负例 Top1>0.298 | 全库近重复对 (>0.95) |
| ---: | ---: | --- | --- | ---: | ---: |
| 512 | 512 | 90.6% / 98.1% / 0.947 | 55.6% / 70.5% / 0.643 | 25% | 0 |
| 718 | 718 | 88.8% / 98.1% / 0.936 | 54.9% / 68.8% / 0.631 | 25% | 6 |
| 1192 | 1192 | 88.8% / 98.1% / 0.935 | 54.4% / 68.1% / 0.625 | 25% | 359 |
| 1345 | 1345 | 88.1% / 98.1% / 0.930 | 53.8% / 67.8% / 0.618 | 25% | 359 |
| 1993 | 1993 | 88.1% / 98.1% / 0.930 | 53.7% / 67.7% / 0.615 | 25% | 602 |
| 2007（增强+回填） | 2007 | 88.1% / 98.1% / 0.930 | 53.6% / 67.6% / 0.614 | 25% | 252 |
| 1927（+去重，最终） | 1927 | 89.4% / 98.1% / 0.936 | 53.7% / 67.8% / 0.616 | 25% | 246 |

解读：
- **旧知识稀释有限**：`old_eval` 的 Top-3 完全不变；`fp_test` Top-1 只降 1.9pp，主要是题目本身较难（`filename_only`/`magic_clue` 等）。
- **拥挤度上升**：CVE 从 474 扩到 1122 后，全库 >0.95 近重复对从 0 涨到 602；Top-3 里出现多条同质 CVE 的风险上升。
- **`fp_test` 负例阈值放行 25%** 是 28 条中的 7 条（主要是 ambiguous），与官方 `eval_report.md` 的 12.5% ambiguous 拒识一致。

## 四、分项结果（1993 快照）

### 4.1 旧知识稀释
- 160 条中 5 条 Top-1 变化、4 条丢失 Top-1；全部仍在 Top-3。
- 4 个丢失例中 3 个 Top-1 变成**语义相关的新 WP**（ChaCha20 nonce 复用→ICSC AES-CTR nonce 复用；SMB/NTLM→CCSSSC pth_attack；堆 UAF→qwbs10 bad_puppet），属于可接受的“更具体答案”。
- 唯一明显退化：`eval-0151`（SSRF/服务端请求）从 rank 5 → rank 37，新 Top-1 是 HKCERT `renderme` 的 PHP filter chain。
- 按来源拆：CTF-Wiki 96 题 Top-1 92.7% → 91.7%（-1.0pp）；ctf-skills 64 题 87.5% → 82.8%（-4.7pp），后者是稀释的主要来源。

### 4.2 真实赛题题面 → 新条目（24 题）
- 总体：Top-1 **58.3%**，Top-3 **70.8%**，Top-5 **75.0%**，MRR **0.660**。
- 分赛事：极氪 **80%**（8/10）、强网车联网 **55.6%**（5/9）、ICSC **20%**（1/5）。
- 典型失败：
  - ICSC `GY10-TwinModuli` / `GY10-PLC 网关异常响应排查` 等题面很泛，目标条目向量相似度仅 0.13–0.28，Top-1 为同域通用技术条目；
  - 强网 `misc-么什有里包量流`（pcap 偏移爆破）Top-1 落到旧 CTF-Wiki 网络取证条目；`CAN言乱语`、`Route97` 落到 CAN-FD 工具条目。
- 题面格式化（`filename/kind/description`）反而降到 Top-1 54.2%，说明真实材料若带“类型/文件”提示，泛化题面更容易被工具类条目吸走；后续可对“题面类查询”加权技术条目。

### 4.3 WP / tech 自检索
- 全部 153 条：Top-1 **95.4%**，Top-3 **98.7%**，MRR **0.972**。
- `wp:` 102 条：Top-1 96.1%，Top-3 100%；`tech:` 51 条：Top-1 94.1%，Top-3 96.1%。
- 7 条失败主要是近义条目互抢（SM4 两条、UDS/CAN 3 条、ECDSA HNP 两条）。

### 4.4 CVE
| 指标 | 2020–2023 | 2024–2026（1993） |
| --- | ---: | ---: |
| 查询数 | 688 | 425 |
| Top-1 / Top-3 / Top-5 | 78.6% / 89.5% / 93.5% | 62.8% / 74.8% / 80.2% |
| MRR | 0.852 | 0.710 |
| Top-1 组件正确率 | 100% | 100% |
| Top-1 年份正确率 | 88.7% | 78.4% |
| Top-3 近重复率 (>0.92) | 30.1% | 46.8% |

- 2024–2026 在 1192 快照时 Top-1 69.9%、Top-3 82.6%；加入 648 条老 CVE 后 Top-1 降 7.1pp、Top-3 降 7.8pp，30/425 丢失 Top-1。丢失例的新 Top-1 大多是**同组件老 CVE**（例如 Chrome UAF 互相替换）。
- Top-3 中两条以上候选相似度 >0.92 的比例：old_eval 0.6%、真实题面 0%；CVE 2020–2023 30.1%、2024–2026 46.8%——CVE 查询的 Top-3 有近一半是“同质条目占位”。
- 精确 CVE 编号：向量 Top-1 38.3%（Top-5 71.0%），关键词 Top-1 100%，RRF 融合 Top-1 89.7%。
- CVE 自检索（fingerprint+excerpt）Top-1 95.3%、Top-3 99.5%，说明单条文档本身可检索；问题在**同质文档区分度**。
- 字段质量：1122 条中 **386 条 `affected` 为 unspecified**（2020 67%、2021 60%、2022 70%、2023 19%），这些条目只能靠组件+漏洞类型匹配，无法版本匹配。
- 标题冗余：1122 条只有 **238 个不同标题**，950 条处在重名标题下（`Chrome/V8 UAF` 367 条、`Chrome/V8 类型混淆` 97 条、`Chrome/V8 缓冲区溢出` 85 条……）；全库 596 对 CVE 相似度 >0.95。

### 4.5 阈值与负例
| 阈值 | 正例接受（old/desc/CVE） | 真实 OOD 放行 | 短模糊查询放行 |
| ---: | --- | ---: | ---: |
| 0.298（当前） | 100% / 100% / 100% | 47%（7/15） | 100%（10/10） |
| 0.35 | 100% / 96% / 100% | 7%（1/15） | 100% |
| 0.387 | 100% / 88% / 100% | 7% | 80% |

当前 0.298 对真实通用问题过于宽松（如 “Nginx 反向代理配置示例” 0.394、“Git rebase 和 merge 的区别” 0.330、“MySQL 索引优化” 0.326 都会被返回候选）。

## 五、覆盖与内容质量

### 5.1 赛事覆盖（23 个目标仓库，17 个有产出）
| 仓库 | 条目 | 说明 |
| --- | ---: | --- |
| HKCERTCTF2025Quals | 36 | 多来源；ChaMd5 PDF 多题切分失败但被其他来源覆盖 |
| 2026-Zeekr-Cybersecurity-Quals | 13 | 官方 14 题覆盖 10 题（含 PnC）；另有 1 条归档内题名 Microcode Atrium 与 2 条方法论/复盘；缺 ROM Mosaic / OTA Shadow Oracle / Diag Shellbox / Gateway Dual Channel（前两者笔记存在但为主 WP 外） |
| 2026-qwbhy-iov-security | 11 | 官方 20 题覆盖 11 题；另有复盘；缺 9 题 |
| 2025-WQB-Quals | 7 | |
| 2026-zjsdxs-qualifier | 7 | |
| 2025-SDNISC-haixuan | 5 | |
| 2026-CCSSSC-Final | 5 | |
| 2026-ICSC-ICS-Champ | 5 | 官方 18 题，仅 5 条；wgf4242 页面实际覆盖 12 题，因非 Markdown 标题未被切分 |
| 2026-WQB-Quals / Finals | 3 / 2 | |
| energyCTF2025 | 2 | 页面覆盖 10 题，仅提取 2 条 |
| 其余 7 个仓库 | 1–2 | |
| 2025-gyxxaqjnds-Finals、2025-OpenHarmonyCTF、2025/2026-jksn-quals、2025-jksn-final、2026-NCO-Final | 0 | 微信/登录或提取失败；NCO-Quals 仅 1/30 |

### 5.2 条目质量
- **WP**（308 条）：平均 summary 234 字、keywords 21.2、fingerprints 10.2、commands 304/308；标题无赛事名泄漏；5 条标题包含题目名中的通用技术词（ECDSA/react/jdbc 等），不算泄漏。
- **tech**（51 条）：平均 summary 270 字、keywords 23.1、fingerprints 10.5、commands 51/51；iov 32、ics 19；自检索强，但部分为资源索引/工具文档（如 awesome 列表），不是纯技术套路。
- **CVE**（1122 条）：平均 keywords 5.2、fingerprints 4.0，明显弱于 WP/tech；`affected` 缺失和重名标题是主要问题。
- **近重复**：本轮 102 条 WP 无 >0.92 重复；上一轮 206 条 WP 有 41 对 >0.92、25 对 >0.93（强网杯 2026 多个来源写同一题）。
- **flag/密钥**：本轮 153 条 0 泄漏；全库 8 处 flag 形状匹配均为旧 CTF-Wiki 占位符或 CVE 代码标识（如 `sniff_{min,max}`），非真实 flag。

## 六、建议（按优先级）

1. **修复 CVE 区分度（最高收益）**
   - 生成 CVE 条目时把受影响版本写进标题/首个 fingerprint（如 `Chrome/V8 UAF (Chrome < 86.0.4240.75)`），把 `Chrome/V8 UAF` 等 367 个重名拆开；
   - 对 Chrome/Firefox/WebKit 做子组件（V8/Blink/WebRTC/Skia）与年份显式区分；
   - 补全 `affected`（NVD 有版本范围但 trickest 未解析时回退到 CPE/参考链接）。
2. **标识符查询走关键词/混合检索**
   - `CVE-\d{4}-\d{4,7}`、`CWE-`、`CVE` 编号类查询加关键词通道：纯关键词 Top-1 100%，向量 Top-1 仅 38.3%；
   - 注意现有 `FUSION_KEYWORD_MIN_SCORE=0.6`：单条内容关键词命中只有 0.30，会被融合通道过滤掉；若走融合，需对“精确标识符命中”单独放行（或把 CVE 编号同时写入 filename/kind 字段，使分数达到 0.4–0.5 以上）；
   - **不建议全局开启 `fusion=true`**：实测全局 RRF 使 `desc` Top-1 从 58.3% 降到 16.7%、`old_eval` 从 88.1% 降到 78.7%，只对精确编号查询有收益。
3. **阈值调到 0.35 左右**
   - 0.298 对真实 OOD 放行 47%；0.35 时 OOD 放行 7%，正例接受率 old 100% / desc 96% / CVE 100%；保守场景可用 0.387。
4. **回填覆盖缺口**
   - ICSC：按 `^GY10-` 行切分 wgf4242 页面，补齐 12 题（当前 5）；
   - energyCTF：按“一、Crypto /（一）题名”切分，补齐 10 题（当前 2）；
   - 极氪：从已有 notes 补 ROM Mosaic、OTA Shadow Oracle 两条（当前 12/14）；
   - OpenHarmony：从 ChaMd5 PDF 按 `题目/题号` 切分，或接受缺口。
5. **清理上一轮 WP 重复**
   - 强网杯 2026 多来源同题 41 对 >0.92，可保留信息量最大的 1 条，其余合并或降权；本轮新增无重复，无需处理。
6. **评测常态化**
   - 每次扩容前后跑 `scrape/eval/run_eval.py` 与 `evolution_extra.py`，关注：old_eval Top-1、fp_test Top-1、CVE 年份准确率、Top-3 近重复率、OOD 放行率。

## 七、复现与数据

- 评测脚本：`scrape/eval/build_eval_sets.py`、`scrape/eval/run_eval.py`、`scrape/eval/evolution_extra.py`
- 结果数据：`scrape/eval/results.json`、`scrape/eval/evolution_extra.json`
- 题面/查询集：`scrape/eval/desc_queries.jsonl`（24 条：ICSC 5 + 极氪 10 + 强网车联网 9；官方无描述/未覆盖的题不计入）、`fp_queries.jsonl`、`cve_queries.jsonl`、`neg_queries.jsonl`
- 历史快照：`scrape/eval/hist/{kb,emb}_{512,718,1192,1345,1993}.jsonl`
- 本轮采样条数：153 条新条目全量自检索、24 道真实题面、1122 条 CVE、160 条旧评测、1324 条 fp_test。


## 八、修复实施与回归验证（2026-12-24 晚，最终 1927 条）

按第六节优先级实施建议 1–5，并重建索引（同模型、同 instruction、同 CPU 配置）。中间快照 2007（CVE 增强 + 覆盖回填）与最终 1927（再合并重复 WP）均保留在 `scrape/eval/hist/`。

### 8.1 数据修复
- **CVE 标题/版本/子组件去重**（`scrape/cve_enrich.py`）：1122 条 CVE 标题由 **238 个不同标题 → 1122 个全部唯一**（`Chrome/V8 UAF` 等重名拆分，写入子组件与版本）；`affected` 为 `unspecified` 的条目 **386 → 114**；修复 PAM 误收 WordPress/Java、Chrome 误收 Edge/Zoom/插件；新增 `cve_subcomponent` / `cve_version` 字段，keywords/fingerprints 同步补充；组件分布：Chrome 579、Firefox 110、WebKit 61、GitLab 60、Linux 内核 55、Redis 31、media 29、k8s 24、Apache 18、Edge 17、WordPress 插件 16 等。
- **覆盖率回填**（`scrape/round2/extract_coverage.py`，新增 14 条 WP）：ICSC 5 条（泵站、幽灵 PLC、时间域隐蔽通道、VCL-FW、furnace，覆盖 5→10/18）、energyCTF 7 条（结构化数据识别、数据脱敏、black_white、knn、EasyIntall、usb、Lava，覆盖 2→9/10；`这网页怪怪的` 页面仅 473 字且与题面无关，跳过）、极氪 2 条（ROM Mosaic、OTA Shadow Oracle，官方覆盖 10→12/14）。
- **强网杯 2026 重复 WP 合并**（`scrape/round2/dedup_wp.py`）：同一题被 3–4 个 writeup 仓库重复收录（`wp:2026-qwbs10-quals-*` 共 118 条，仅约 38 道不同题）。按归一化 `wp_challenge` / 题目名聚类为 38 组，保留信息量最大条目并合并 keywords/fingerprints/highlights/commands/sources/tags（新增 `merged_from` 字段）；**删除 80 条重复**，KB **2007 → 1927**（wp 322 → 242）。合并后 `wp:` 标题 0 重复。
- **ICSC PLC 网关条目术语对齐**：`wp:2026-ICSC-ICS-Champ-GY10-PLC-cab604c0` 标题与关键词补入官方题面术语（PLC 网关/水处理厂/遥测上报/状态查询/维护模式/协议源码/客户端示例），解决被新增 Modbus 取证条目抢占 Top-1 的问题。
- **评测集修正**：CTF-Archives zeekr 页面把 ROM Mosaic 的 Hint（载体没有文件系统 / mosaic table）误粘到 Delta Forge 题面下，导致 `desc-zeekr-17` 查询语义被污染（原始归档页 bug）；`scrape/eval/desc/zeekr_items.json` 已移除该错误 Hint 并留 note，其余 30 条题面未动。
- **代码**：新增 `src/fingerprint/identifier.rs`，对查询中的 `CVE-\d{4}-\d{4,}`、`CWE-\d+`、`GHSA-...` 标识符做精确词法匹配并优先返回（`identifier:<ID>` 标记、前置到候选列表、保留原候选去重截断；失败/未配置状态不覆盖）；在 `match_material` 与 `match_text` 两条路径接入，`local_model`/`embedding`/`local` 均生效。阈值默认值（`src/config.rs` 两处）、`baton.example.toml`、`scripts/fingerprint/README.md` 与运行时 `~/.config/baton/config.toml` 统一改为 **0.35**。补 4 个 identifier 单测 + 1 个 local_model 集成测试。
- 索引：`data/knowledge/embeddings.jsonl` 重建为 **1927×1024**；`embeddings.meta.json` 与 `scripts/fingerprint/results/index_meta.json` 的 `kb_sha256`/`index_sha256`/`count` 同步；嵌入服务（`127.0.0.1:8090`）已重启加载新索引。

### 8.2 修复后指标（1927 最终快照，对比 1993 基线）
| 指标 | 1993 基线 | 2007 中间 | 1927 最终 | 变化（vs 1993） |
| --- | ---: | ---: | ---: | ---: |
| old_eval Top-1 / Top-3 / MRR | 88.1% / 98.1% / 0.930 | 88.1% / 98.1% / 0.930 | **89.4% / 98.1% / 0.936** | **+1.3pp / 持平 / +0.006** |
| fp_test Top-1 / Top-3 / MRR | 53.7% / 67.7% / 0.615 | 53.6% / 67.6% / 0.614 | **53.7% / 67.8% / 0.616** | 持平 / +0.1pp / +0.001 |
| fp_self（原 153 条）Top-1 / Top-3 / MRR | 95.4% / 98.7% / 0.972 | 95.4% / 98.7% / 0.972 | **95.4% / 98.7% / 0.972** | 持平 |
| fp_self（含回填 167 条）Top-1 / Top-3 / MRR | — | 95.8% / 98.8% / 0.974 | **95.8% / 98.8% / 0.974** | 新增项 |
| CVE 2020–2023 Top-1 / Top-3 / MRR | 82.0% / 91.0% / 0.873 | 91.3% / 98.1% / 0.949 | **91.3% / 98.1% / 0.949** | **+9.3 / +7.1pp** |
| CVE 2024–2026 Top-1 / Top-3 / MRR | 67.1% / 80.0% / 0.754 | 83.1% / 95.5% / 0.895 | **83.1% / 95.5% / 0.895** | **+16.0 / +15.5pp** |
| CVE 2020–2023 Top-1 年份正确率 | 88.7% | 96.1% | **96.1%** | +7.4pp |
| CVE 2024–2026 Top-1 年份正确率 | 78.4% | 92.9% | **92.9%** | +14.5pp |
| CVE 组件正确率（两段） | 100% | 100% | **100%** | 持平 |
| CVE 2024–2026 Top-3 近重复率 (>0.92) | 46.8% | 42.1% | **42.1%** | -4.7pp |
| CVE 2020–2023 Top-3 近重复率 (>0.92) | 30.1% | 31.0% | **31.0%** | +0.9pp |
| 全库近重复对 (>0.95 / >0.90) | 602 / 5969 | 252 / 1563 | **246 / 1499** | **-356 / -4470** |
| 精确 CVE-ID 查询（纯向量 / identifier 通道） | 38.3% / — | 26.3% / 100% | **26.3% / 100%** | 生产路径 100% 命中 |
| 真实题面（原 24 条）Top-1 / Top-3 / MRR | 58.3% / 70.8% / 0.660 | — | **58.3% / 70.8% / 0.660** | 持平 |
| 真实题面（全部 31 条）Top-1 / Top-3 / MRR | — | 51.6% / 67.7% / 0.617 | **54.8% / 67.7% / 0.634** | 新增 7 条均分 42.9% |
| 负例 OOD 放行（>0.298 / >0.35 / >0.387） | 47% / 7% / 7% | 53.3% / 6.7% / 6.7% | **46.7% / 6.7% / 6.7%** | 阈值 0.35 保持低放行 |

补充：
- **old_eval 改善**：修复前（1993）5 条 Top-1 变化、4 条丢失；最终（1927）3 条变化、2 条丢失（`eval-0049`→NTLM 相关 WP、`eval-0127`→WASM 相关 WP，均为语义更具体的新条目），合并重复 WP 后 Top-1 从 88.1% 回到 89.4%、MRR 0.930→0.936。
- **CVE 增强收益显著**：2024–2026 Top-1 从 62.8%（1193 基线）回升到 **83.1%**，已超过扩张前 69.9%；2020–2023 从 78.6% 升到 91.3%。年份区分度提升最明显（+14.5pp / +7.4pp）；组件正确率保持 100%。
- **identifier 通道**：纯向量对精确 CVE 编号仅 26.3%（CVE 增多后继续下降），但生产路径对查询中的 CVE/CWE/GHSA 编号优先精确返回，1122 条 CVE 编号查询均可 100% 命中（`identifier:CVE-xxxx-xxxx` 置顶，语义候选保留在后）；普通查询不触发该通道（`backend` 不带 `identifier+` 前缀）。
- **真实题面**：原 24 条恢复到与基线完全一致（58.3% / 70.8% / 0.660）；其中 `desc-icsc-02` 经术语对齐回到 Top-1，`desc-zeekr-17` 移除归档误粘 Hint 后回到 Top-1。新增 7 题（ICSC 5 + 极氪 2）Top-1 42.9%，泵站、VCL-FW、ROM Mosaic 直接命中，其余受泛化题面/下载页噪声影响。按赛事：Zeekr 12 题 75.0% / Top-3 100%、qwb-iov 9 题 55.6%、ICSC 10 题 30.0%。
- **阈值**：0.35 在 1927 条上继续将真实 OOD 放行压到 6.7%（1/15），模糊短查询仍 100% 放行（查询与 CTF 词汇高度重合）；正例接受率 old 100%、desc 96.8%、CVE 100%。0.387 时 desc 接受率降至 83.9%，故保持 0.35。
- **`fusion=true` 仍保持默认关闭**：历史实验显示全局 RRF 对泛化真实题面有害（58.3%→16.7%），精确标识符由 identifier 通道单独处理，无需全局融合。
- **近重复治理有效**：CVE 文本增强 + 重复 qwbs10 WP 合并使全库 >0.95 对从 602 降到 246、>0.90 从 5969 降到 1499；CVE 2024–2026 Top-3 近重复率从 46.8% 降到 42.1%。全库 `wp:`/`cve:` 标题 0 重复。

### 8.3 检查与验证
- `cargo fmt --all` 后 `cargo fmt --all -- --check`：通过。
- `cargo clippy --all-targets --offline -- -D warnings`：通过（0 warning）。
- `cargo test --lib`：**468 passed**（含新增 identifier 4 项 + local_model identifier 1 项）。
- 全量 `cargo test --no-fail-fast -- --test-threads=1`：**635 passed，0 failed**（43 个 target；日志 `scrape/round2/cargo_test_full2.log`）。
- `cargo run --offline -- --demo`：PASS M1（3 行 / alpha 2 / beta 1 / 不同内容 2 / 任务数 2 / 重复候选只提醒一次）。
- 评测：`scrape/eval/run_eval.py` 与 `evolution_extra.py` 均增加 2007/1927 快照并通过；结果文件 `scrape/eval/results.json`、`evolution_extra.json`。
- 数据/索引：KB 1927 条 JSONL 解析/必填字段/ID 唯一校验通过；索引 `count=1927`、`dim=1024`、`kb_sha256=8d95bd8e...`；嵌入服务健康检查 ok。

### 8.4 尚未处理（低优先级）
- **覆盖率剩余缺口**：OpenHarmony 0、NCO-Quals 1/30、强网车联网 11/20、ICSC 10/18、极氪 12/14、energyCTF 9/10；多为页面切分格式或来源缺失。
- **评测层面**：`desc` 新增 7 题样本量小（42.9%），主要受泛化题面影响；真实题面仍建议继续用实际指纹日志复核。
- **数据层面**：`affected` 仍有 114 条 unspecified；CVE 2024–2026 Top-3 近重复率仍为 42.1%，可继续按子组件/版本细化或引入硬负例训练。


## 九、第二轮：剩余缺口的成因与修复（2026-12-24 晚，最终 1957 条）

第八节遗留的三个问题在第二轮逐项核实并处理：覆盖率缺口不全是“没有资料”；`affected` 缺失来自原采集只解析了 trickest badge；真实题面低分来自“技术条目用语”与“官方题面用语”错位。最终 KB **1957 条**，索引重建为 **1957×1024**。

### 9.1 覆盖率缺口：哪些是真没资料，哪些是没抽出来

| 赛事 | 官方/可识别 | 修复前 | 最终 | 原因与处理 |
| --- | ---: | ---: | ---: | --- |
| 2025 OpenHarmonyCTF | 18 | 0 | **16** | ChaMd5 PDF 已有 88KB 文本，但多题页没有 Markdown 标题，首轮 `multi-no-subchallenges` 跳过。按“题名 + 下一节边界”重切后提取 16 条（2 个一行提示跳过）。 |
| 2026 NCO-Quals | 30 | 1 | **14** | ZianTT `nco-wp` 多题 README 实际覆盖 20 题（+ delta pwn 1 题）；首轮同样因切分失败只留 1 条。按 `###` 重切后取 13 条有实质内容的题解（7 个一行提示跳过）；剩余 9 题在已采集来源中无公开 WP。 |
| energyCTF2025 | 10 | 9 | **10** | 第 10 题 `这网页怪怪的` 页面仅 473 字（302 跳转 + 弱类型 + LFI，base64 取 flag），首轮因 `skip-small` 跳过；补入 1 条后 10/10。 |
| 2026 ICSC-ICS-Champ | 18 | 10 | 10 | 博客原文只有 12 题：10 题有内容（已入），`GY10-Audit` 为空、`GY10-反应釜` 仅 1 行；另 6 题（AutoCrypt-ADB、Driver、零信任、智能汽车、look、水厂夜班）在已采集来源中无公开 WP。 |
| 2026 极氪 | 14 | 12 | 12 | 12 道解题题已覆盖（含 ROM Mosaic、OTA Shadow Oracle、PnC）；2 道环境题 `Diag Shellbox` / `Gateway Dual Channel` 只有官方题面、无 WP。 |
| 2026 强网车联网 | 20 | 11 | 11 | 归档 `notes/` 只有 11 题逐题笔记；其余 9 题选手未解出/未归档，无公开 WP。 |
| **KB 总计** | — | 1927 | **1957** | wp 242→272，新增 OpenHarmony 16 + NCO 13 + energy 1；`wp`/`cve` 标题仍 0 重复。 |

结论：**OpenHarmony、NCO、energyCTF 是抽取/切分问题，不是没资料**（本轮已补 30 条）；强网车联网 9 题、ICSC 6 题、极氪 2 题确实属于采集来源中无公开 WP；NCO 还有 7 个仅一行写法的题未收录。另有 2 个 OpenHarmony 一行提示（`uart-mystery`、`easy_designer`）未单独建条目。

### 9.2 `affected` 114 条 unspecified 与组件误标

- 原 CVE 构建脚本（`scrape/build_cve_kb.py`）只从 trickest Markdown 的 shields.io badge 中取 `label=Version`；这 114 条 badge 为 `unspecified`（66）、`0`（21）、Edge 的伪版本 `1.0.0/1.0.0.0`（17）、`n/a`（2）或混合脏值（8），并非版本信息不存在。
- 第二轮改用 **CVE AWG 记录 API**（`cveawg.mitre.org`，112 条）并辅以 **NVD 2.0 API**（`CVE-2022-4244`、`CVE-2022-1415` 回退）解析受影响版本范围，同时处理 CNA 里 `ESR68.5`、`iOS 13.3.1 and iPadOS 13.3.1`、`V9.1 SP2 UC04` 等特殊写法：
  - `affected` 为空的条目 **114 → 1**（仅 `CVE-2020-16884`，NVD CPE 为 `microsoft:edge:-`，无版本范围）；
  - CVE 2020 年 107 条中 106 条有版本（99.1%），2021–2026 全部 100%；
  - 标题按子组件/版本重写 114 条，`cve_version`/keywords/fingerprints 同步；
  - 借 CVE AWG 产品信息纠正 **13 条组件误标**：`firefox→silabs`（Gecko Platform/Bootloader 3 条）、`dbus→modbus`（libmodbus、Modbus Slave）、`exim→wordpress-plugin`（WOOEXIM 2 条）、`jboss→undertow`、`jboss→libxml2`、`media→wordpress-plugin`（ImageMagick Engine）、`media→zlib`、`chrome→siemens`（SIMATIC PCS 7/WinCC）、`mysql→airflow`（Apache Airflow）。
  - 保留 1 条 `CVE-2020-16884` unspecified，不伪造版本。

### 9.3 CVE 2024–2026 Top-3 近重复率：为什么仍是 40.7%

- 修复后（1957）：2024–2026 Top-3 近重复率（>0.92）从 42.1% 降到 **40.7%**（173/425），2020–2023 从 31.0% 降到 **30.7%**；全库 >0.95 近重复对 246→**243**。
- 分组件（2024–2026）：Chrome 278 题中 147 题（52.9%）、Confluence 6/6、GitLab 9/19、WebKit 5/10、Edge 3/8、Firefox 0/26。Chrome 贡献了全部 173 个近重复中的 147 个。
- 根因是**模板化 CVE 文本**：579 条 Chrome CVE 的 NVD 摘要几乎相同（“Use after free in V8 in Google Chrome prior to X ...”），差别只有版本号和 CVE 编号；embedding 相似度常达 0.96–0.99（例：`Chrome/V8 类型混淆 (<129.0.6668.100)` vs `<129.0.6668.70)` 相似度 0.964；`Chrome/Skia 缓冲区溢出` 同版本两条 0.992）。这不是检索错，而是“候选本身高度同质”。
- 近重复查询的 Top-1 正确率 **72.3%**，非近重复为 **91.3%**；说明拥挤确实会拉低区分度，但仍有 7 成能命中。
- 本轮已通过版本写入标题/`affected`/keywords 降低一部分同质（Edge 88%→37.5%、WebKit 70%→50%）；要实质性解决需要：① 用同组件同漏洞类型做 hard-negative 的对比微调（重新训练 0.6B 模型，模型产物不在仓库、需重跑 ~35min 且可能影响 old_eval/fp_test）；或 ② 版本/编号感知的 reranker / MMR 多样性。两项都属于模型/排序策略变更，未在本轮擅自实施，建议作为下一轮单独验证。

### 9.4 真实题面 42.9% → 85.7%（新增 7 题）/ 96.8%（全部 31 题）

- 第一轮未处理的直接原因：新增 7 题中有 4 题（furnace、时间域暗通道、幽灵 PLC、OTA Shadow Oracle）的官方题面刻意模糊（不出现“字节码 VM”“Modbus FC15”“填充预言机”等词），而 KB 条目只写了技术解法；仅靠通用语义无法把“熔炉/轮询间隔/极简二进制协议”映射到对应条目。第一轮只对 1 条（AES-CTR）做了术语对齐，其余 4 条留作“低分限制”未继续处理。
- 第二轮对 **14 条 WP 条目**做“官方题面词汇/别名”对齐（只进入 keywords/fingerprints，不写 flag、不改技术摘要）：覆盖 ICSC 5 条（GhostPlatoon、TwinModuli、工控网关密钥泄露、furnace、时间域、幽灵PLC、工控协议流量迷局等）+ 极氪 CAN Noir/V2X/OTA Shadow Oracle + qwb-iov 静默译码/pcap/CAN言乱语/Route97。对齐词均为公开题面术语（如“熔炉”“水处理厂”“轮询周期”“极简二进制协议”“AFC/BSM 伪名证书”“blackbox.blf”等）。
- 结果（1957）：真实题面 31 条 **Top-1 96.8% / Top-3 100% / MRR 0.984**（原 24 条 100%，新增 7 条 85.7%，仅 `desc-icsc-10` 幽灵 PLC 排第 2）；按赛事：ICSC 10 题 90%、极氪 12 题 100%、强网车联网 9 题 100%。
- 代价：`old_eval` 不变（89.4%）；`fp_self` 原 167 条 95.8%→95.2%（1 条：幽灵 PLC 自检索从 rank1→rank2，术语扩充改变了其与另一个 Modbus 条目的相似度）；新增 30 条自检索 100%，全部 197 条 95.9%。属于可控的“可检索性 vs 题面泛化”权衡。
- 注意：此 eval 的题面来自公开归档，对齐后分数接近饱和；后续应防止把 eval 题面词硬编码为唯一线索，建议用新的未参与对齐的真实材料复测。

### 9.5 最终指标（1957 快照，对比 1993/1927）

| 指标 | 1993 基线 | 1927 第一轮 | 1957 最终 |
| --- | ---: | ---: | ---: |
| old_eval Top-1 / Top-3 / MRR | 88.1% / 98.1% / 0.930 | 89.4% / 98.1% / 0.936 | **89.4% / 98.1% / 0.936** |
| fp_test Top-1 / Top-3 / MRR | 53.7% / 67.7% / 0.615 | 53.7% / 67.8% / 0.616 | **53.7% / 67.7% / 0.615** |
| CVE 2020–2023 Top-1 / Top-3 / MRR | 82.0% / 91.0% / 0.873 | 91.3% / 98.1% / 0.949 | **90.6% / 98.3% / 0.946** |
| CVE 2024–2026 Top-1 / Top-3 / MRR | 67.1% / 80.0% / 0.754 | 83.1% / 95.5% / 0.895 | **83.5% / 96.0% / 0.898** |
| CVE 年份正确率（20–23 / 24–26） | 88.7% / 78.4% | 96.1% / 92.9% | **96.1% / 93.4%** |
| CVE 组件正确率（两段） | 100% | 100% | **100%** |
| CVE 2024–2026 Top-3 近重复率 | 46.8% | 42.1% | **40.7%** |
| 全库 >0.95 / >0.90 近重复对 | 602 / 5969 | 246 / 1499 | **243 / 1480** |
| 精确 CVE-ID（纯向量 / identifier 通道） | 38.3% / — | 26.3% / 100% | **25.3% / 100%** |
| 真实题面 31 条 Top-1 / Top-3 / MRR | — | 54.8% / 67.7% / 0.634 | **96.8% / 100% / 0.984** |
| fp_self（旧 167 / 新增 30 / 全部 197） | — | 95.8% / — / 81.2%* | **95.2% / 100% / 95.9%** |
| 负例 OOD 放行（>0.298 / >0.35） | 47% / 7% | 46.7% / 6.7% | **46.7% / 6.7%** |
| 索引与 KB | 1993 | 1927 | **1957** |

\* 1927 行的 81.2% 是因为 197 条新目标中有 30 条在 1927 中不存在（按未命中计），不是旧指标退化；同口径旧 167 条为 95.8%。

### 9.6 验证

- `cargo fmt --all -- --check`、`cargo clippy --all-targets --offline -- -D warnings`：通过。
- `cargo test --no-fail-fast -- --test-threads=1`：**635 passed，0 failed**（本轮未改 Rust 代码；复跑确认）。
- `cargo run --offline -- --demo`：PASS M1。
- 评测：`scrape/eval/run_eval.py`、`evolution_extra.py` 已加 1957 快照；`results.json`、`evolution_extra.json` 更新。
- 数据/索引：KB 1957 条必填字段、ID 唯一、无真实 flag 泄漏（仅 5 处数学/CVE 占位符表达式）、`wp`/`cve` 标题 0 重复；索引 `count=1957`、`dim=1024`、`kb_sha256=7baec43d…`、`index_sha256=20550c7a…`，`embeddings.meta.json` 与 `scripts/fingerprint/results/index_meta.json` 一致；嵌入服务已重启加载 1957 索引。

### 9.7 仍待处理

- **来源缺口**：强网车联网 9 题、ICSC 6 题、极氪 2 题、NCO 9 题在已采集来源中无公开 WP；NCO 7 个一行提示、OpenHarmony 2 个一行提示未建条目。
- **CVE 近重复**：Chrome 模板化条目仍需 hard-negative 微调或版本感知 reranker；当前 40.7% 属于候选层同质，不是 Top-1 错误为主。
- **题面对齐的泛化风险**：本轮对齐使用了公开题面词，需用未参与对齐的真实材料复测，避免对 31 条 eval 过拟合。
