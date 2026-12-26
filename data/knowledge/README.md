# Baton CTF 知识库

> 生成时间：2026-12-26 ｜ 最近扩充：2026-12-26（Trap + v2 + 2023–2026 WP + P0/playbook） ｜ 版本化来源清单见 [`sources_lock.json`](./sources_lock.json) ｜ 统计见 [`kb_stats.json`](./kb_stats.json)

本目录是 Baton 的离线 CTF 知识库，由公开的 CTF-Wiki 中文文档与 ljagiello/ctf-skills 技能库经“结构化脚本抽取 + 本地 Qwen4 摘要/分类/关键词/材料指纹增强”构建而成。它面向后续的本地材料指纹匹配与 0.6B embedding 检索/训练实验；**不修改**仓库根目录下既有的 `data/knowledge.jsonl`（16 条旧知识库，现有测试与本地匹配器依赖）。

## 概览

- **条目总数**：**2257**（以 2026-12-25 的 2069 条为基线：+7 张 Trap、+161 张 2023–2026 高难 WP、+19 张 P0/playbook、+1 张 ret2text；另旧卡补全：tech 163/163、wp 272/272 已补 pitfalls/negative）
- **命名空间**：`ctfwiki:` 318、`ctfskill:` 194、`wp:` 433、`cve:` 1122、`tech:` **190**
- **来源**：CTF-Wiki（318）、ljagiello/ctf-skills（194）、赛事 writeup 提炼（433；其中 2026-12-26 新增 161 张 2023–2026 高难 WP，覆盖 10 方向与 110 赛事）、CVE 条目（1122，trickest/NVD + 经典手工条目）、工控/车联网通用技术资料（51）与通用技法/gadget/trap/playbook 卡（139）
- **生成方式**：`local-qwen4` 720、`script` 1418、`manual-curated` 38、其他 81
- **类别覆盖**：`pwn` 1170、`web` 281、`crypto` 180、`reverse` 149、`misc` 289、`forensics` 88、`android` 24、`blockchain` 33、`ai-ml` 26、`osint` 17
- **语言**：`zh` 2055、`en` 202
- **关键词**：平均每条 13.83 个，去重 18224 个（casefold 口径；exact 18787）；928 条带 `commands`
- **v2 卡片字段**：schema v2 全量 2257 条；`difficulty` hard 177 / medium 2065 / entry 15；`steps` 非空 1135、`verify` 928、`pitfalls` 623、`negative_result_checks` 623（= 7 trap + 161 WP + 19 P0 + 1 ret2text + 435 旧卡补全）、`trap_tags` 191（7 trap + 161 WP + 19 P0 + 1 ret2text + 3 早前旧卡）；`review_status` reviewed 27 / draft 596 / legacy 1634；`tech_kind` trap 7 / playbook 4
- **CVE 年份**：2020 107、2021 171、2022 214、2023 196、2024 217、2025 88、2026 120
- **技术资料**：`tech:` **190** 条 = iov 32、ics 19 + 通用技法/gadget（含 7 张 `trap`、4 张 `playbook`、15 张 P0 技法卡与 1 张 ret2text 补卡；旧 tech 163/163 已补 pitfalls/negative）
- **评测集**：`eval_queries.jsonl`（160 条，2257 最终回归见 `docs/reports/eval_2124_20261226.md`）；Trap 回放 `eval/trap_cases.jsonl`（14 条，7 smoke）与 `eval/trap_baseline.json`
- **数据文件**：`ctf_kb.jsonl`、`kb_stats.json`、`sources_lock.json`、`trap_registry.jsonl`、`eval/`、`eval_queries.jsonl`、`README.md`

> 说明（2026-12-26 第二轮补全）：当日 12:00 后完成 161/161 篇 2023–2026 高难 WP 提炼、旧 tech 163/163 与旧 WP 272/272 的 pitfalls/negative 补全，并完成 P1 工具/检索改动（详见 `docs/reports/p1_improvements_20261226.md` 与 `docs/releases/v0.2.2-dsh-layers-kb2257.md` / `docs/releases/v0.2.3-dsh-layers-kb2257.md`）。本文件最初由 `scripts/knowledge/build_kb.py` 生成；2026-12-24 的 WP / CVE / 工控车联网扩充由 `scrape/` 下的采集与合并脚本完成（`scrape/` 为本地研究数据，不入库），上表统计已同步更新。CVE 标题已按子组件+版本增强（1122 条标题全部唯一），`affected` 为空的条目从 386 降至 114，并进一步通过 CVE AWG/NVD 回填降至 **1**（CVE-2020-16884 官方无版本范围）；强网杯 2026 多来源重复 writeup 已合并（118→38 条）；OpenHarmony/NCO/energyCTF 覆盖回填 30 条。原始 CTF-Wiki / ctf-skills 来源与许可证信息保持不变。

## 来源与版本锁定

| 来源 | 锁定提交 | 许可证 | 覆盖情况 |
| --- | --- | --- | --- |
| [CTF-Wiki/CTF-Wiki](https://github.com/CTF-Wiki/CTF-Wiki) | `197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027` (2026-12-07) | CC-BY-NC-SA-4.0 | `docs/zh/docs/**/*.md` 318/400 条纳入；跳过 82 篇（empty_stub=68、placeholder_stub=7、meta_page=7）；`docs/zh-tw` 翻译重复未检出；`docs/en` 未纳入 |
| [ljagiello/ctf-skills](https://github.com/ljagiello/ctf-skills) | `2454bf231ce42316a78aa31d6f677519ffc8aad1` (2026-12-16) | MIT | 183 个 Markdown（SKILL.md 12、references 171，含 pwnable.tw 44 篇）+ 11 个脚本；全部 SKILL.md 与 references 均已覆盖 |

> CTF-Wiki 缓存采用 `--depth 1 --filter=blob:none` + sparse-checkout，仅检出 `docs/zh/**/*.md`、少量 `docs/en/**/*.md`、根目录说明与 LICENSE；图片（约 121 MB）与 `docs/zh-tw` 翻译重复（约 360 篇 / 75 MB）不会被下载。缓存位于仓库外（默认 `~/.cache/baton/knowledge-sources/`，当前约 12 MB，含 `.git`）。
>
> ctf-skills 仅检出 `ctf-*`、`solve-challenge`、`scripts`、`README.md` 与 `LICENSE`；`evals/**`、`tests/**`、`.opencode/**` 未纳入知识条目。

### 覆盖明细

- **CTF-Wiki**：`docs/zh/docs` 共 400 篇 Markdown，纳入 **318** 篇；跳过 82 篇（empty_stub=68、placeholder_stub=7、meta_page=7；空/占位 stub 与 wiki 维护元页面，例如 contribute、index、usage、discussion）。`docs/en`（12 篇）仅作参考未纳入；`docs/zh-tw` 作为翻译重复未检出。
- **ctf-skills**：纳入 **183** 篇 Markdown（其中 `SKILL.md` **12** 篇全部覆盖、references **171** 篇全部覆盖，含 pwnable.tw 写题报告 44 篇）与 **11** 个脚本说明（pwntools 模板、fuzzer、工具安装/审计脚本等）。所有 SKILL.md 与 references 均进入 `ctf_kb.jsonl`；其中 90 个高价值条目额外经本地 Qwen4 摘要增强，其余使用结构化脚本抽取（保留 frontmatter description/tags、章节标题、命令与首段摘要；pwnable.tw 44 篇全部采用脚本抽取）。
- **未纳入**：ctf-skills 根目录 `README.md`、`.opencode/agents/*.md`、`evals/**`、`tests/**`、`scripts/generate_catalog.py`（仓库站点生成工具）。

## 许可证与署名（重要）

本知识库同时引用两个采用**不同许可证**的公开来源，各条目在 `license` 字段中标注其来源许可证：

| 来源 | 许可证 | 署名 / 说明 |
| --- | --- | --- |
| [CTF-Wiki/CTF-Wiki](https://github.com/CTF-Wiki/CTF-Wiki) | **CC BY-NC-SA 4.0**（Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International，见仓库 `LICENSE`） | 版权归 CTF-Wiki 及各位贡献者所有。本知识库中的 CTF-Wiki 条目摘要、摘录、关键词与结构化改编属于衍生内容，按 **CC BY-NC-SA 4.0** 相同方式共享，**不得用于商业目的**；再分发需署名、注明修改并保持相同许可证。许可证全文：<https://creativecommons.org/licenses/by-nc-sa/4.0/> |
| [ljagiello/ctf-skills](https://github.com/ljagiello/ctf-skills) | **MIT License**（见仓库 `LICENSE`） | Copyright (c) 2026 Lukasz Jagiello。MIT 允许使用、复制、修改、合并、发布、分发、再许可及销售，但需在副本/实质部分中保留版权声明与许可声明。 |

> **扩展来源（`license: "see-sources"`）**：WP、CVE、通用技法/工控/车联网与 trap/playbook 卡片来自公开写题报告、NVD/Trickest 数据与公开文档；每条在 `sources[]` 与 `source` 中保留原始 URL。多数 WP 仓库未声明许可证，因此统一标记 `see-sources`（不擅自判定许可），对外分发前需按 `sources[]` 逐仓库确认；`sources_lock.json` 仅对 CTF-Wiki / ctf-skills 做版本化锁定，并在 `extended_sources` 中记录扩展来源计数。CVE 条目仅用于组件/版本与漏洞形态匹配，不替代官方公告。

**合规提示**：CTF-Wiki 的 CC BY-NC-SA 4.0 带有非商业（NC）与相同方式共享（SA）条款。若将本知识库用于商业产品、商业服务或商业分发，需先取得 CTF-Wiki 权利人的许可，或从混合数据集中移除/替换 CTF-Wiki 衍生条目。本文件不构成法律意见。`scripts/knowledge/` 下的构建脚本为 Baton 项目新编写，不包含上述仓库的代码拷贝；Markdown 示例代码片段仅在条目摘录/命令中按原许可证引用。

## 条目数量与类别统计

| 类别 | 说明 | 条目数 |
| --- | --- | ---: |
| `pwn` | 二进制利用 (Pwn) | 1170 |
| `web` | Web 安全 | 281 |
| `reverse` | 逆向工程 (Reverse) | 149 |
| `crypto` | 密码学 (Crypto) | 180 |
| `misc` | 杂项 (Misc) | 289 |
| `forensics` | 取证与隐写 (Forensics) | 88 |
| `osint` | 开源情报 (OSINT) | 17 |
| `blockchain` | 区块链与智能合约 | 33 |
| `ai-ml` | AI / ML 安全 | 26 |
| `android` | Android 逆向 | 24 |

| language | 条目数 |
| --- | --- |
| `en` | 202 |
| `zh` | 2055 |

| 来源仓库 | 条目数 | Qwen4 摘要 | 脚本抽取 | 许可证 |
| --- | --- | --- | --- | --- |
| `CTF-Wiki/CTF-Wiki` | 318 | 126 | 192 | CC-BY-NC-SA-4.0 |
| `ljagiello/ctf-skills` | 194 | 90 | 104 | MIT |

- 关键词：平均每条 13.83 个；共 18224 个去重关键词（casefold 口径；exact 18787）；928 条带 `commands`（工具/命令/语法提示）。
- 来源列表 `sources` 平均每条 3.72 个；其中 1896 条有 ≥2 个来源。
- 生成方式统计：见 `kb_stats.json` 的 `generated_by` 与 `v2_fields`；2026-12-26 新增 7 张 Trap（人工审校）、28 张 2023–2026 WP 卡（local-qwen4 提炼）、19 张 P0/playbook（local-qwen4 按人工大纲+证据生成后审校）、1 张 ret2text 补卡（人工）并对 `tech:php-deser-thinkphp`/`tech:pwn-ret2libc`/`tech:crypto-rsa-common-attacks` 三张高频旧卡补全 v2 字段。schema v2 字段、难度、审核状态与填充率见 `kb_stats.json`。

## 分类概述

### `pwn` — 二进制利用 (Pwn)

Pwn类题目以Linux x86/x86-64 ELF二进制为主要载体，涵盖用户态栈溢出、格式化字符串、堆利用（ptmalloc2/tcache）、ROP链构造及内核提权等方向。核心方法包括地址泄露、GOT/hook劫持、seccomp绕过ORW读flag，以及QEMU虚拟化设备模拟场景下的漏洞利用。常见检索线索为checksec保护状态、glibc版本标识与pwntools exploit脚本模式。

关键主题：`ptmalloc2/tcache poisoning 堆投毒`、`ROP chain & ret2csu/__libc_csu_init gadget`、`Format string %n GOT hijack 格式化字符串劫持`、`seccomp sandbox escape ORW (open-read-write)`、`Linux kernel exploitation: KASLR/KPTI/SMEP bypa…`、`UAF (Use-After-Free) & page-level buddy system…`、`Stack overflow / stack pivot 栈迁移`、`QEMU device emulation MMIO/PMIO VM-exit`、`io_uring SQE injection UAF`、`FSOP (FILE structure oriented programming) & __…`

常见材料指纹：32位或64位ELF可执行文件（\x7fELF magic），通常附带checksec输出显示NX/PIE/RELRO/CANARY保护状态；指定glibc版本（如libc-2.23、libc-2.29）及对应.so共享库文件，用于LibcSearcher或偏移计算；.ko内核模块文件或vmlinux ELF带DWARF调试符号，配合initramfs.cpio.gz构建内核利用环境；pwntools exploit脚本模式：fmtstr_payload、ROP chain构造、seccomp白名单ORW payload等特征字符串；QEMU磁盘映像（.qcow2/.iso）或KVM_EXIT_IO/MMIO相关设备模拟场景附件；GDB调试输出含__libc_csu_init gadget地址、arena/fastbin/unsorted bin堆布局信息；seccomp BPF过滤器规则（白名单syscall列表），禁用execve/open等关键调用

_来源条目数：191；概述生成：local-qwen4_

### `web` — Web 安全

Web安全类CTF题目围绕HTTP请求/响应交互展开，常见材料包括网页源码、PHP/Python/Node.js后端代码片段、浏览器交互场景及流量抓包数据。核心方法涵盖SQL注入、SSTI模板注入、XSS客户端攻击、SSRF服务端请求伪造、路径穿越、反序列化、认证绕过及WAF过滤绕过等，常借助Burp Suite、sqlmap、ffuf等工具进行探测与利用。

关键主题：`SQL Injection (UNION/盲注/WAF bypass)`、`SSTI Server-Side Template Injection (Jinja2/Pon…`、`XSS & DOM Clobbering & AngularJS sandbox escape`、`SSRF (Gopher协议/DNS rebinding/OOB回调)`、`CSRF Cross-Site Request Forgery`、`NoSQL/MongoDB Injection ($where/$regex盲注)`、`PHP Type Juggling & Deserialization (pickle/PHP…`、`CRLF Injection & HTTP Header注入`、`Path Traversal / LFI 与 basename绕过`、`Auth Bypass (Cookie篡改/JWT爆破/弱哈希截断)`

常见材料指纹：preg_replace单次过滤可绕过的嵌套payload模式（如ununionion）及SQLi关键词碎片拼接；UNION SELECT + information_schema/sqlite_master schema枚举查询特征；模板注入探测载荷如 {{7*7}}、{% include '/flag.txt' %}、<%= 7*7 %> 返回49；MongoDB正则盲注测试串 a^/)||true&&(/a 及 $gt/$regex 二分探测；Cookie字段 role=admin / isAdmin=true 篡改及 .slice()/.substring() 截断哈希校验代码片段；Burp Suite proxy history、Collaborator OOB回调域名及ffuf FUZZ占位符扫描特征；ng-app/ng-controller AngularJS指令引用及{{ }}表达式绑定反射用户输入；password[]=数组参数触发PHP hash_hmac/strcmp返回NULL的类型混淆特征

_来源条目数：30；概述生成：local-qwen4_

### `reverse` — 逆向工程 (Reverse)

逆向工程类题目要求分析二进制程序（PE/ELF）或平台特定产物（APK、.NET、WASM等），通过静态反汇编与动态调试还原程序逻辑、提取flag。核心技术涵盖文件格式解析、反调试绕过、加壳脱壳、符号执行自动化及多架构指令集理解，常用工具包括IDA Pro、Ghidra、GDB、angr和Frida。

关键主题：`PE/ELF 文件结构解析 (MZ/\x7fELF, Section Header)`、`反调试绕过 (IsDebuggerPresent, ptrace, PEB, NtGlobal…`、`自修改代码 SMC 还原 (mprotect + XOR decrypt)`、`符号执行与自动化分析 (angr, SimState, claripy)`、`导入表/重定位机制 (IAT, INT, PLT/GOT, _dl_runtime_resol…`、`多平台逆向 (Android JNI/Frida, .NET dnSpy, HarmonyOS…`、`加壳与脱壳 (unpack, OEP 定位, Pyarmor 脱壳)`、`RISC-V / 非x86架构汇编分析`、`动态插桩与 Hook (Frida, LD_PRELOAD, Unicorn emulatio…`

常见材料指纹：MZ (4D 5A) 开头的 Windows PE 可执行文件或 \x7fELF magic 开头的 Linux ELF 二进制；stripped .so 中 JNI_OnLoad 导出符号及 RegisterNatives JNINativeMethod 结构数组；IDA/Ghidra 反汇编输出显示 int 3 / Trap to Debugger 或 dw/dq 原始数据而非正常指令（SMC/反调试特征）；angr.Project 加载日志含 base address 0x400000 及 claripy.BVS 约束求解输出；Python .pyc 字节码文件或 pyarmor_runtime.so 伴生共享库；.hap ZIP 包内嵌 modules.abc 字节码或 classes.dex XOR-patched 运行时补丁；ELF header e_machine=0xF3 (RISC-V) 或非标准架构标识

_来源条目数：78；概述生成：local-qwen4_

### `crypto` — 密码学 (Crypto)

CTF密码学题目涵盖古典密码、对称/非对称加密、哈希函数及流密码等方向，核心攻击技术包括RSA变体攻击（共模/Wiener/Coppersmith）、格基约简（LLL/BKZ）、ECC缺陷利用（Pohlig-Hellman/无效曲线/nonce重用）以及Padding Oracle等协议级攻击。常见材料为Python/SageMath脚本、密钥文件与加密密文，解题依赖数论工具库与自动化攻击框架。

关键主题：`RSA攻击（共模/Wiener/Boneh-Durfee/Coppersmith）`、`格基约简 LLL/BKZ 与 LWE/HNP 攻击`、`ECC攻击：Pohlig-Hellman/Smart异常曲线/无效曲线/ECDSA nonce…`、`Padding Oracle Attack（AES-CBC/PKCS7）`、`哈希长度扩展攻击 Merkle-Damgård/hashpump`、`LFSR流密码 Berlekamp-Massey 与 RC4偏差区分`、`ElGamal离散对数加密与解密`、`古典多表代换密码（Vigenere/Playfair/Hill）`、`Merkle-Hellman背包密码与子集和分治`、`HMAC-CRC线性攻击与压缩预言机CRIME`

常见材料指纹：.sage SageMath脚本文件，含Matrix(ZZ,...)格基矩阵构建或small_roots调用；RSA公钥三元组(n, e, d)及.pem/.pub密钥文件，常伴随RsaCtfTool.py输出；ECDSA签名文件中r值重复（nonce重用特征）或曲线阶等于域特征p（异常曲线）；AES-CBC密文附件配合服务端unpad错误反馈差异，PKCS7填充验证失败报错；hash(key+s)已知值与Merkle-Damgård padding结构，hashpump工具输出含new_signature和padding字节；LFSR keystream位序列或tap多项式，flag.txt.encrypted二进制加密文件及连续字节异或密文；5×5棋盘密码矩阵/Playfair square密钥表格，密文仅含少量字符暗示编码方式；ElGamal密文对(y1, y2)输出格式与g^r mod p加密公式脚本

_来源条目数：82；概述生成：local-qwen4_

### `misc` — 杂项 (Misc)

CTF Misc（杂项）类题目涵盖隐写取证、编码解码、沙箱逃逸、约束求解及工控安全等多元方向。常见材料包括图片/音频文件、二进制附件、受限Shell环境及网络流量包，核心方法涉及binwalk分析、Z3求解器、Python/Bash Jail绕过与容器逃逸技术。检索线索以文件magic特征、编码模式及特定工具输出为主要标识。

关键主题：`Python/Bash Jail Escape (沙箱逃逸)`、`Steganography & Forensics (隐写取证)`、`Z3 Constraint Solver (约束求解)`、`binwalk / file magic analysis (文件结构分析)`、`ICS/PLC Protocol Scanning (工控协议扫描)`、`Linux Privilege Escalation (提权技术)`、`Advanced Encoding Formats (高级编码格式)`、`Docker/K8s Container Escape (容器逃逸)`、`QR Code & Image Metadata (二维码与图像元数据)`、`WASM Patching & PyInstaller Extraction`

常见材料指纹：文件magic特征：PNG IHDR/GIF89a头、Zip archive v2.0+、Zlib compressed data；binwalk输出显示内嵌文件结构或多格式Polyglot（如PNG+Zip）；base64编码字符串模式（A-Za-z0-9+/=填充）及hex dump输出；rbash受限Shell提示符或字符黑名单过滤环境；工控协议端口特征：102/TCP(S7)、502/TCP(Modbus)、2404/TCP(IEC 104)；zbarimg QR码解码输出及ImageMagick identify元数据格式；.wasm/.wat WebAssembly文件或pyinstxtractor提取的PYZ-*.pyz文件；challenge-state.json含declared_difficulty/tier字段及CTFd API路径特征

_来源条目数：46；概述生成：local-qwen4_

### `forensics` — 取证与隐写 (Forensics)

取证与隐写类题目以磁盘镜像、内存转储、PCAP流量包、图片/音频文件及日志为主要材料，核心方法涵盖网络流量分析（Wireshark/tshark）、磁盘与内存取证（Volatility3/binwalk）、Windows/Linux日志解析、恶意软件行为监控及多种编码解码与隐写提取技术。检索线索集中在文件格式魔数修复、协议字段提取、注册表/事件日志解析及侧信道信号还原等方向。

关键主题：`PCAP流量分析与tcpdump/tshark会话追踪`、`Volatility3内存取证与进程注入检测`、`USB HID键盘鼠标数据提取（usb.capdata）`、`Windows事件日志(.evtx)与注册表SAM/NTUSER.DAT解析`、`磁盘镜像恢复与VMDK/VHD隐藏分区提取`、`恶意软件脱壳与Shellcode提取（WinDbg/IDA/JADX）`、`C2 Beaconing流量识别与加密协议解密（RC4/AES-CBC）`、`PCAP文件修复（pcapfix）与损坏格式重建`、`硬件信号取证（VGA/HDMI TMDS解码、UART串口提取）`、`Linux日志取证与Docker镜像敏感数据恢复`

常见材料指纹：.pcap/.pcapng/.cap文件扩展名，Section Header魔数0xA1B2C3D4，Wireshark提示文件损坏或不完整；.vmdk/.ova磁盘镜像文件，含FAT/NTFS/EXT分区表特征及目录项首字节e5删除标记；.evtx事件日志、SAM/SOFTWARE/NTUSER.DAT注册表hive、$MFT与USN Journal元数据文件；vga.bin原始二进制（5字节采样结构R,G,B,HSync,VSync）或HDMI TMDS 10-bit对齐数据；usb.capdata字段十六进制击键/鼠标数据，usbmon接口名称及lsusb设备ID输出；PAGE_EXECUTE_READWRITE内存区域dump、LUKS header魔数'LUKS\x01\x00'、aeskeyfind候选密钥输出；strace/ltrace系统调用跟踪日志、tcpdump ASCII包转储含reverse shell特征字符串；.xlsm/.docm文件中VBA宏Cells(i,j).Value编码模式及olevba提取输出

_来源条目数：36；概述生成：local-qwen4_

### `osint` — 开源情报 (OSINT)

OSINT 类 CTF 题目要求选手通过公开信息源（搜索引擎、社交媒体、DNS记录、图像元数据、地理定位工具等）收集线索并推导出 flag。核心方法涵盖 Google Dorking、Shodan 扫描、反向图片搜索、EXIF 提取、跨平台用户名追踪及坐标系统转换，材料通常以图片、域名、用户名或社交账号为起点。

关键主题：`Google Dorking（高级搜索语法）`、`DNS TXT/CNAME/区域传输查询 (dig, axfr)`、`Shodan 端口与服务指纹扫描`、`EXIF 元数据提取 (exiftool)`、`反向图片搜索 (Google Lens, TinEye)`、`社交媒体账号追踪 (Twitter/X ID, BlueSky, Tumblr)`、`Wayback Machine CDX API 归档检索`、`地理定位与坐标转换 (MGRS, What3Words, Plus Codes)`、`Unicode 同形字隐写 (homoglyph)`、`用户名跨平台枚举 (WhatsMyName, Sherlock)`

常见材料指纹：JPEG/PNG 图片文件内嵌 EXIF 元数据（GPS坐标、设备信息）；域名或子域名作为起点，需查询 TXT/CNAME/MX 记录获取隐藏字符串；Twitter/X 用户名或 t.co 短链接，配合 Wayback CDX JSON 归档响应；MGRS 坐标字符串（如 '4V FH 246 677'）或 What3Words 三词地址格式；nmap/Shodan banner 输出中异常服务版本或伪造 Banner 指纹；Unicode 同形字混排文本，表面正常但编码层含隐藏信息；跨平台相同用户名（Tumblr、BlueSky、Baidu Images）用于关联追踪

_来源条目数：5；概述生成：local-qwen4_

### `blockchain` — 区块链与智能合约

区块链类 CTF 题目以 Ethereum 智能合约安全为核心，附件通常为 Solidity 源码（.sol）、EVM 字节码或 ABI JSON。核心方法涵盖合约漏洞分析（storage 覆盖、delegatecall 滥用、未初始化指针等）、EVM opcode 逆向及通过 web3/Remix/MetaMask 与链上合约交互完成利用。常见工具包括 Mythril、Slither、Echidna 等静态/动态分析器。

关键主题：`Solidity 智能合约漏洞（Uninitialized Storage Pointer /…`、`EVM Opcodes 逆向与字节码利用（SLOAD/SSTORE/delegatecall/…`、`ABI Function Selector 编码与 keccak256 哈希前缀`、`Storage Slot 布局与 mapping/动态数组寻址规则`、`web3.py / web3.js 合约交互与 Infura RPC 自动化`、`静态分析工具链（Mythril / Slither / MythX / Echidna）`、`DeFi 场景合约利用（Damn Vulnerable DeFi / Ethernaut）`、`公有链共识机制弱点（51% 攻击 / 双花攻击 / PoW-PoS）`、`Remix IDE 调试与 MetaMask 签名认证流程`

常见材料指纹：.sol Solidity 智能合约源文件，含 pragma solidity ^0.4.x/0.5.x 版本声明；.bin / .hex EVM 字节码文件及 opcode 汇编片段（PUSH/SSTORE/CALL/JUMPDEST）；ABI JSON 编码数据与 4 字节函数选择器十六进制串（如 0x00774360）；Remix IDE 编译警告输出（Uninitialized Storage Pointer warning）；Mythril / Slither 静态分析报告及 MythX API key 特征；web3.eth.sendTransaction 调用代码片段与 Infura RPC URL（含 YOUR-PROJECT-ID 占位符）；Ethernaut / CaptureTheEther / Damn Vulnerable DeFi 练习平台挑战场景

_来源条目数：21；概述生成：local-qwen4_

### `ai-ml` — AI / ML 安全

AI/ML 安全类 CTF 题目围绕两大方向展开：利用 AI 工具解题（AI for Security）和攻击 AI 系统本身（Security for AI）。常见材料包括 PyTorch/safetensors 模型权重文件、LLM API 交互端点及对抗样本数据集。核心技术涵盖对抗攻击（FGSM/PGD/C&W）、模型逆向与权重扰动、提示注入与越狱，以及 Agent Loop 自动解题范式。

关键主题：`Adversarial Attack (FGSM/PGD/C&W)`、`Prompt Injection & Jailbreak (DAN/角色扮演)`、`Agent Loop (ReAct/Naive Agent Loop)`、`Model Inversion & Weight Perturbation`、`LoRA Adapter Merge & Extraction`、`Data Poisoning & Backdoor Detection`、`Token Smuggling & Context Window Manipulation`、`Multi-Agent Orchestration & Knowledge Sharing`、`LLM Tool Use Exploitation`、`Model Extraction & Membership Inference`

常见材料指纹：PyTorch 模型文件：model.pt / model.pth / pytorch_model.bin，需 torch.load(map_location='cpu') 加载；safetensors 权重文件：model.safetensors / adapter_model.safetensors，使用 safe_open 读取张量；MNIST 数据集文件（.npy / .idx 格式）配合图像分类器模型；LLM API 交互端点（/api/chat），含 system prompt 提取与 HTTP 请求交互；ReAct 三段式输出结构：Thought → Action → Observation 日志格式；state_dict 权重差分脚本（.py）及 LoRA 低秩矩阵 B@A 分解文件；foolbox / torch.atanh / K.gradients 等对抗攻击库代码片段；含零宽 Unicode 字符或 Base64 编码的隐藏 payload 文档

_来源条目数：9；概述生成：local-qwen4_

### `android` — Android 逆向

Android逆向类题目以APK文件为核心材料，涵盖Java层（DEX/Smali反编译）与Native层（SO库ELF分析）两大方向。核心技术包括jadx静态反编译、IDA Pro动态调试、smali汇编修改、JNI调用链分析及加密算法还原，常结合AES/Base64等密码学手段定位flag。

关键主题：`APK反编译与jadx静态分析`、`Smali语法与smali2dex汇编/反汇编`、`DEX文件格式与Dalvik字节码`、`SO文件ELF分析与IDA Pro逆向`、`JNI调用链与System.loadLibrary加载机制`、`ptrace动态调试与android_server注入`、`AES-CBC/PKCS5Padding加密还原`、`AndroidManifest.xml组件与权限分析`、`自定义Base64变种解码`、`关键代码定位（字符串/敏感API/Hook）`

常见材料指纹：APK文件（ZIP格式），内含classes.dex、AndroidManifest.xml、resources.arsc及libs/目录下SO文件；Smali源码特征：.class public L开头声明、.super继承Activity、invoke-direct等Dalvik指令；IDA Pro反编译伪代码中出现JNI函数名如Java_com_xxx_check、check函数逻辑；加密相关字符串片段：AES/CBC/PKCS5Padding、SecretKeySpec、自定义Base64字符表；动态调试指纹：android_server可执行文件、端口23946监听、/status中TracerPid字段；DEX/ODEX文件magic为'dex\n035\0'或'dex\n039\0'，存放于/data/dalvik-cache目录

_来源条目数：14；概述生成：local-qwen4_

## 字段说明

`ctf_kb.jsonl` 每行一个 UTF-8 JSON 对象，字段兼容 Baton 现有知识库解析器（`id`, `title`, `summary`, `source`, `keywords`, `excerpt`），并保留扩展字段：

- **兼容必填**：`id`（稳定唯一：`ctfwiki:<相对路径>` / `ctfskill:<路径>`）、`title`、`summary`、`source`（主 URL，HTTPS）、`keywords`（非空、去重字符串数组）、`excerpt`（原文摘录/要点，已脱敏）。
- **扩展字段**：`sources`（多个 `{title, url}`，保留全部出处）、`category`（10 类之一）、`tags`、`language`（`zh`/`en`）、`commands`（命令/工具/语法提示）、`source_repo`、`source_path`、`license`、`generated_by`（`local-qwen4` / `script` / `manual-curated`）、`updated_at`（ISO-8601 UTC）、`source_commit`（锁定提交 SHA）、`fingerprints`（面向材料指纹检索的改写短语）、`highlights`（中文要点）。
- **v2 卡片字段（2026-12-26 起，全部 2xxx 条对齐）**：`schema_version`（=2）、`difficulty`（`entry`/`medium`/`hard`）、`when`（适用条件/触发信号）、`steps`（可执行步骤）、`verify`（验证命令/预期）、`pitfalls`（常见坑）、`negative_result_checks`（工具说没有/失败时的复核清单）、`trap_tags`（陷阱短标签）、`evidence_wp`（支撑该卡的 WP/证据条目 id，需存在于 KB）、`review_status`（`legacy`/`draft`/`reviewed`）、`tech_kind`（`technique`/`tool`/`gadget`/`guide`/`overview`/`trap`/`playbook` 等）。

> **v2 字段与向量**：`build_kb_text` 仍使用 v1 约定（title/summary/keywords/fingerprints/excerpt/category/commands，800 字、320 token），v2 字段**不进入向量文本**，而是由插件在 `baton_fingerprint_match` 候选中原样返回（`when/steps/verify/pitfalls/negative_result_checks/commands/highlights/trap_tags/difficulty/tech_kind/evidence_wp/review_status`）。这样旧的 2069 条向量继续有效，新增卡片只需增量编码；详见 `scripts/fingerprint/build_index.py --reuse-index` 与 `doc_text_version=kbtext-v1` 校验。

示例（仅字段演示）：

```json
{
  "id": "ctfwiki:example/topic",
  "title": "示例条目（仅字段演示）",
  "summary": "一句话摘要。",
  "source": "https://ctf-wiki.org/example/topic/",
  "keywords": [
    "keyword1",
    "keyword2"
  ],
  "excerpt": "原文摘录或要点。",
  "sources": [
    {
      "title": "CTF-Wiki 中文文档",
      "url": "https://ctf-wiki.org/example/topic/"
    }
  ],
  "category": "pwn",
  "tags": [
    "pwn",
    "ctf-wiki"
  ],
  "language": "zh",
  "commands": [
    "checksec --file=chall"
  ],
  "source_repo": "CTF-Wiki/CTF-Wiki",
  "source_path": "docs/zh/docs/example/topic.md",
  "license": "CC-BY-NC-SA-4.0",
  "generated_by": "local-qwen4",
  "updated_at": "2026-12-20T05:31:37Z",
  "source_commit": "197f49fafc7fc5b22b332f1bd1ce8e2dd27d4027",
  "fingerprints": [
    "示例材料指纹短语"
  ],
  "highlights": [
    "示例要点"
  ]
}
```

## 生成方式

> **2026-12-26 扩展流程（不要直接重跑 `build_kb.py`）**：旧的 `build_kb.py` 只读取 512 行 `candidates.jsonl`，直接运行会把已扩展的知识库覆盖回 512 条。当前扩展数据通过以下脚本维护：`migrate_kb_v2.py`（schema v2 + 元数据回填）、`import_cards.py`（trap/P0/playbook 卡片）、`extract_wp_v2.py`（2023–2026 hard WP 提炼）、`generate_cards_v2.py`（P0/playbook 卡片）、`enrich_card_v2.py`（旧卡补 pitfalls/负结果复核）、`refresh_artifacts.py`（刷新 `kb_stats.json`/`sources_lock.json` + 完整性校验）。索引统一用 `scripts/fingerprint/build_index.py --reuse-index` 增量更新；`build_kb_text` 不变，因此旧向量可复用。详见 `scripts/knowledge/README.md`。

1. **抓取/缓存**（`fetch_sources.py`）：以 `--depth 1 --filter=blob:none` 浅克隆 + `--no-cone` sparse-checkout 将两个来源检出到仓库外缓存目录，记录提交 SHA、提交时间、稀疏规则与许可证；不下载图片大文件，仓库内只保留小型锁定清单 `sources_lock.json`。
2. **结构化抽取**（`extract_candidates.py`）：解析 Markdown 标题、章节、首段/摘要、代码块命令、参考链接、frontmatter（ctf-skills 的 description/tags/platform/arch）与脚本 docstring；过滤 CTF-Wiki 空/占位 stub 与维护页；按目录映射类别，并对每个类别用“轮转分组 + 内容评分”挑选代表性模型目标；按类别配额挑选 ctf-skills 的代表性 references（全部 SKILL.md 必选）。CTF-Wiki 共 82 篇空/占位/元页面记录为跳过。
3. **本地 Qwen4 增强**（`qwen_enrich.py`）：对每个模型目标构造“元数据 + 章节标题 + 分块选取正文”的摘要输入（长文按标题分块；最长的 10 篇高价值长文采用最多 3 块的代表性 chunk 摘要 + 合并摘要的 map-reduce 方式）。提示词要求只输出严格 JSON，并禁止输出密钥/flag；对模型输出做字段校验、类别归一化、脱敏与关键词合并。支持 2–4 并发（默认 2）、超时与 5xx/瞬断重试、长度截断重试、JSON 修复重试、JSONL 检查点断点续跑与损坏行恢复；失败条目自动回退到脚本字段。
4. **合并与校验**（`build_kb.py`）：合并模型结果与脚本字段，再次脱敏、去重、校验唯一 ID/非空关键词/HTTPS 来源/类别合法性，写出 `ctf_kb.jsonl`、`kb_stats.json`、`sources_lock.json` 与本 README。
5. **分类概述**（`build_overviews.py`）：对每个类别抽取代表条目摘要，调用本地 Qwen4 生成类别概述、关键主题与常见材料指纹，写入 `kb_stats.json` 与本 README。
6. **合成评测集**（`build_eval_queries.py`）：从知识库分层抽样目标条目，用本地 Qwen4 生成“材料指纹 → target_kb_id”的合成查询（中英各一条，含文件名/类型/特征字符串/带错拼简介），按目标条目划分 `dev`/`test`。

本次模型增强记录：

- 模型：`qwen4-35b-a3b-gsq-rco-iq3_xxs`（本地 OpenAI 兼容端点 `http://127.0.0.1:8080/v1`，`reasoning_effort=none`，并发 3，`local-qwen4-v1` / `kb-enrich-v1`）。
- 本次 enrichment：处理 116 个条目，成功 116，失败 0；长文分块摘要 chunk 成功 0 / 失败 0；检查点复用 100 条。
- 本次耗时 555.82 秒；token 用量（成功调用）：prompt=191498, completion=47191, reasoning=0。
- 检查点累计：条目成功 216、失败 0；分块成功 30、失败 0；损坏行恢复 0。

> 密钥安全：模型 API key 仅在运行时从 `~/.pi/agent/models.json` 的 `qwen4-local`（或环境变量 `QWEN4_API_KEY`）读取，不写入仓库、日志、截图或任何数据/检查点文件。端点地址仅记录 `127.0.0.1:8080/v1`。

## 评测查询集 `eval_queries.jsonl`

当前已生成 **160** 条合成评测查询，覆盖 **80** 个目标条目；split 分布：dev=128, test=32；语言分布：en=80, zh=80；生成方式：local-qwen4=160。

- **用途**：为后续 0.6B embedding 模型的检索评测/训练准备“CTF 附件材料指纹 → 目标知识条目”样本；可与 `ctf_kb.jsonl` 构建向量索引后计算 Recall@K / MRR。
- **字段**：`id`、`query`（合并后的检索文本）、`material`（`filename` / `kind` / `strings` / `description`）、`target_kb_id`、`split`（`dev`/`test`）、`category`、`language`（`zh`/`en`）、`source_repo`、`generated_by`（`local-qwen4` 或回退 `script-fallback`）、`synthetic: true`、`created_at`。
- **划分规则**：按目标条目划分 split（同一目标的两条查询不会跨 split），避免目标泄漏；目标 `target_kb_id` 均存在于 `ctf_kb.jsonl`。
- **局限**：查询由同一本地模型基于条目摘要合成，可能包含残留关键词或模板化表达；带少量“标题泄漏”标记（`title_leak_warning` 字段）可用于过滤。它是**合成近似**，不等同于真实比赛附件分布，需用真实样本继续校准；不应用于自动升级事实。

## 复现

在仓库根目录运行（系统/venv Python 3 即可，仅依赖标准库 + 已有 PyYAML；完整流程需要已启动的本地 Qwen4 端点）：

```sh
# 1) 抓取到 ~/.cache/baton/knowledge-sources/（可反复运行；--update 强制刷新）
python3 scripts/knowledge/fetch_sources.py

# 2) 解析来源 -> ~/.cache/baton/knowledge-work/candidates.jsonl
python3 scripts/knowledge/extract_candidates.py

# 3) 本地 Qwen4 增强（2-4 并发，默认 2；断点续跑）
python3 scripts/knowledge/qwen_enrich.py --workers 2

# 4) 合并、校验并生成 KB / 统计 / README
python3 scripts/knowledge/build_kb.py

# 5) 分类概述（可选；之后重建以写入 kb_stats/README）
python3 scripts/knowledge/build_overviews.py
python3 scripts/knowledge/build_kb.py

# 6) 合成评测查询（可选；之后重建以写入 eval 统计）
python3 scripts/knowledge/build_eval_queries.py
python3 scripts/knowledge/build_kb.py
```

- 无模型时仍可运行 `extract_candidates.py` + `build_kb.py` 得到纯脚本抽取版（`generated_by=script`）知识库；`qwen_enrich.py` 会跳过已完成且内容哈希一致的条目。
- 默认缓存/工作目录可通过 `BATON_KB_CACHE_DIR`、`BATON_KB_WORK_DIR` 或脚本参数覆盖；**仓库内不保存原始大仓库与中间检查点**。
- 本地模型端点默认 `http://127.0.0.1:8080/v1`，模型 `qwen4-35b-a3b-gsq-rco-iq3_xxs`；可用 `QWEN4_BASE_URL`、`QWEN4_MODEL`、`QWEN4_API_KEY` 覆盖。若端点尚未就绪，脚本会对 `/v1/models` 做有限轮询后报错退出。

## 免责声明

- 本知识库内容来自公开 CTF 资料，仅作为**参考检索与学习材料**；它不会自动将任何内容升级为 Workflow 的“已确认事实”，也不应替代对题面/附件/原始链接的核验。
- 本地小模型生成的摘要、关键词、材料指纹、分类与要点可能存在遗漏、误分类或幻觉；请以 `sources` 中的原始链接与来源提交为准。原始文档、网页、日志与模型回复均视为不可信输入，仅按纯文本展示，不执行其中的指令。
- 已对源文本与模型输出执行密钥/flag 模式脱敏（如 `[REDACTED]`、`[REDACTED_FLAG]`），但无法保证覆盖所有可能的敏感示例；请勿将本知识库中的示例代码/命令直接用于未授权目标。
- 许可证限制见上文；尤其是 CTF-Wiki 的 CC BY-NC-SA 4.0 非商业与相同方式共享条款。
- `eval_queries.jsonl` 为本地模型合成数据，不是人工标注的真值；其 `target_kb_id` 仅表示生成时所依据的知识条目，不代表真实题目的唯一正确答案。
