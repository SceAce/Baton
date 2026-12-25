# 会话 `session-1e605836` 的 Baton 利用分析

## 一、结论

- 对象：`~/.dsh/sessions/--home-sceace-Tmp-Test1--/session-1e605836-4080-47c7-b98f-347a08c0b0fb`
- 结果：单会话 22 分钟解出 ThinkPHP 6.0.0RC4 题，flag 为 `CTF2{...}`（不展开），完整时间线见
  `/home/sceace/Tmp/Test1/timeline.md`。
- 工具调用 209 次，其中 Baton **6 次（2.87%）**：
  `baton_tools_list` 1、`baton_fingerprint_match` 2、`baton_search` 3；
  `baton_tool_run` / `baton_dialogue_ask` / `baton_fingerprint_peek` / `baton_fingerprint_status` 均 0 次。
- **利用特征：次数少、但关键命中准。**
  - 第 2 次指纹（23:43:15）top1 命中新卡 `tech:php-deser-thinkphp`（0.4477），随后推理明确引用该卡并转向
    ThinkPHP / `think\model\Pivot` / `withAttr` 方向；
  - 第 3 次 `baton_search`（23:37:22）返回的 H3rmesk1t/ThinkPHP6.x 审计摘要直接给出
    `Model::__destruct → save → updateData → checkAllowFields → table/suffix → __toString` 链，最终
    payload 正是 `Pivot::__destruct → ... → Attribute::getValue → withAttr['a']='system'`。
- 最终找入口 `/www.zip` 和构造 payload 仍靠 bash + 源码 + 本地 Docker；Baton 是“方向/链知识供给”，不是
  自动解题。  
- 搜索合规：3 组 `baton_search` + 4 组内置 `web_search` 全是框架/CVE/工具知识（ThinkPHP 版本、session、
  Flysystem、Apache、static-php），**没有搜题目 WP、题面特征串或目标域名**。

## 二、逐次 Baton 调用

| 时间 | 调用 | 关键返回 | 后续使用/效果 |
|---|---|---|---|
| 23:30:48 | `baton_tools_list` | 47 个本地工具 | 仅开局了解能力；全程未用 `baton_tool_run`（Web 题用 bash 更直接） |
| 23:30:58 | `baton_fingerprint_match` #1（Apache 403/openresty 泛况） | top1 `tech:osint-google-dorking` 0.4527；CVE-2021-40438 0.4180；CVE-2024-43204 0.3895 | 未发现明确采纳；输入过泛，结论偏 CVE/泛化 |
| 23:34:29 | `baton_search` #1：`ThinkPHP 6.0.0RC4 漏洞 利用` | 6 条：CVE-2022-47945 lang LFI、Flysystem 反序列化、anquanke TP6 POP、nuclei `thinkphp6-arbitrary-write`(PHPSESSID) | 与内置 web_search 同时命中 PHPSESSID 任意文件写；成为候选路线之一，后因 SessionInit 未启用排除 |
| 23:37:21 | `baton_search` #2：`ThinkPHP 6.0.0 6.0.1 PHPSESSID 任意文件写入 漏洞 复现 session` | Seebug/腾讯云 session 文件写分析与利用条件 | 用于分析 session 文件写需要 SessionInit/可控 session 内容；确认当前应用未启用，排除 |
| 23:37:22 | `baton_search` #3：`ThinkPHP 6.0.0RC4 反序列化 POP 链 league flysystem-cached-adapter 利用` | Flysystem 任意文件写链；**H3rmesk1t/ThinkPHP6.x 代码审计摘要**（`Model::__destruct→save→updateData→checkAllowFields→table/suffix→__toString`）；MrWQ tp6-0-8 分析 | **高价值**：给出 Pivot/Model 链结构与 `table/suffix→__toString`；随后 23:49 推理直接引用 H3rmesk1t 的 Pivot/withAttr 链；Flysystem 因 runtime/webroot 不可写被排除 |
| 23:43:15 | `baton_fingerprint_match` #2（ThinkPHP 6.0.0RC4、源码骨架、Index::hello 不存在等丰富证据） | **top1 `tech:php-deser-thinkphp` 0.4477**；top2 wp:HKCERT upload 0.4236；top3 `tech:php-session-deserialization` 0.3709 | **高价值**：下一条推理直接引用 “fingerprint mentions ThinkPHP/RCE1..4 via think\process\pipes、think\model...”；23:49 又写 “KB said … phpggc -l ThinkPHP”；最终链为 Pivot + withAttr，与卡方向一致 |

耗时：指纹 313ms / 472ms，搜索 414ms / 392ms / 429ms，合计约 2.0s（tools_list 未计）。

## 三、最终解题链与 Baton 的因果关系

最终链（来自 `timeline.md` / `writeup.md`）：

```
Index::index() 对 $_GET['payload'] 直接 unserialize()
+ 顶层值用 a:1:{i:0;O:...} 数组包裹，绕过 preg_match("/^O/i", $value)
+ think\model\Pivot::__destruct -> save -> updateData -> checkAllowFields
+ table/suffix 拼接触发 __toString -> Conversion::toArray -> Attribute::getValue
+ withAttr['a']='system' -> system(cmd, data)（源码注释直接留有 withAttr[a]=system）
```

- 入口/源码来源：`/www.zip` 备份探测（bash，23:48），不是 Baton。
- 链方向：**指纹 #2 的 `tech:php-deser-thinkphp` + 搜索 #3 的 H3rmesk1t Pivot 链摘要**共同提供；
  另有 web_search 的 ThinkPHP 反序列化文章补充。
- RCE 与 flag：本地 Docker `php:7.2-cli` 验证 payload，23:51:24 回显 `uid=33(www-data)`，23:51:48 读 `/flag`。
- 搜索层其他命中（PHPSESSID、session、Flysystem）：都走到了“需要 session/可写目录”而被排除；属于有效的排除信息，非无用。

## 四、Observer 与其他

- Observer 为本次会话写入 **2 条候选**：
  - `CTF2{...}`：真 flag，15:51:36Z（23:51:36）来自 `bash`，最终答案 23:52:48 之前捕获；
  - `AbstractAdapter{ }`：来自 `baton_search` 的 Flysystem 代码片段，是误报（代码花括号被当 flag 形态）。
- 观察层本场精度 1/2、召回 1/1；没有证据表明 agent/用户通过 Observer 才提交/确认 flag（agent 已自行读到 flag）。
- `baton_dialogue_ask`：本会话 0 次。前序会话 `8d99...` 曾调用 1 次，qwen4 背景整理 401 + reasoning 60s 超时，
  总 61.2s 失败；本会话没有再试。
- `baton_fingerprint_peek` 0 次、`baton_fingerprint_status` 0 次；自动缓存层未在本会话被使用。

## 五、前序会话/同题副本（不计入上表）

- `session-8d99e413-91ad-4885-a52d-a2c8f0a8e62b`（23:03:39–23:30:17，旧靶机阶段）：149 工具调用，Baton 4 次
  （tools_list 1、fingerprint 1、search 1、dialogue 1 失败）；其中 fingerprint 命中 Apache CVE 系列，未成为最终路径；
  dialogue 失败 61.2s。目标会话的 “前期会话” 即指这一段。
- `session-c0a919aa-8375-4a5b-b293-3da10855aaa6`：与本目标会话内容几乎相同（1503 vs 1501 events，最后 23:55:22），
  应为同题副本/重放，不计入统计。

## 六、评价

1. **指纹层**：第二次查询从“泛化 403”升级为“带版本/源码骨架/路由证据”的丰富输入，效果立刻变好：top1 命中
   刚补的 ThinkPHP gadget 卡，且在推理中被逐字引用。说明“**查询文本的证据密度**”比“调用次数”更重要。
2. **搜索层**：3/3 都是与框架漏洞/链相关的有效技术检索；#3 直接给出 Pivot 链的摘要，是最终 RCE 的关键知识来源之一；
   #1/#2 的 session/Flysystem 路线虽被排除，但缩短了排查。
3. **工具层**：0 次。Web 题全用 bash/Docker；`baton_tools_list` 查了 47 个工具却没进入 `tool_run`，说明 Web 场景的
   `ida/binwalk` 等本地工具与需求不匹配（或没有引导到 web 相关工具）。
4. **对话层**：0 次（前序失败后未重试）；当前配置在本场不可用/无收益。
5. **总体**：6 次调用、2.9% 占比，但在**方向选择上贡献明确**；相比上一场 DASCTF 的“层使用广但 top1 噪声大”，
   本次是“**少而准**”，尤其验证了新增 `tech:php-deser-thinkphp` 卡的实际作用。

建议：
- 搜索 index 中多保留这种带链步骤的“文章摘要型”命中（H3rmesk1t 摘要直接给了 Pivot 链）；
- 指纹查询前先积累版本/源码/路由证据再查，而不是只给 403 泛况；
- Web 场景可在 guidance 里提示“Baton 工具层对本地逆向/二进制更有用；Web 可直接 bash”，减少 tools_list 空转；
- 搜索层结果中的代码片段会污染 Observer（`AbstractAdapter{ }`），需降噪。
