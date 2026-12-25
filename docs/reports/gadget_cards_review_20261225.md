# Java/PHP 反序列化 gadget 链补充（2026-12-25）

## 背景

- 目标：补齐 Java / PHP 反序列化 gadget 链内容（原来只有 1 张 Java 通用卡 + 1 张 PHP 通用卡）。
- 22:54 时本地 `8080`（qwen4）与 `8090`（embedding）均未监听，因此本批**没有使用 qwen4 生成**；
  由人工依据 ysoserial / PHPGGC / 公开链分析资料编写，再用 `baton_search` 核对链的触发类与版本约束，
  最后用本地 `qwen3-embedding-0.6b-ctf` 离线计算向量并写入索引。
- 产出：
  - `scrape/eval/gadget_chain_cards_20261225.json` / `.jsonl`：28 张候选
  - Java 16 张：CC1–CC7、CommonsBeanutils1、URLDNS、JRMPClient、Jdk7u21、TemplatesImpl、
    选型速查、Shiro rememberMe、Fastjson autoType、JNDI/LDAP/RMI
  - PHP 12 张：魔术方法触发图、__wakeup 绕过、字符串逃逸、属性/引用编码、Serializable/C: 格式、
    PHPGGC、Laravel、ThinkPHP、Symfony、Monolog、Drupal、SoapClient

## 自审

- 28/28 必填字段齐全，id 唯一、与现有 2041 条无冲突；source 全部为 https URL。
- `build_kb_text` 长度 537–800，13 张在 800 处截断（标题/summary/keywords/fingerprints 均在截断前，
  excerpt 尾部/commands 可能被截）；候选返回主要看 excerpt，核心链路仍在。
- 人工核对并修正：
  - CC5 补充 `SecurityManager` 必须为 null、7u21 无该 readObject、7u80/8+ 可用；
  - CC1/CC3 标明 JDK 8u71 之前；CC6/CC7 标明 CC 3.1–3.2.1 且通常不限 JDK；
  - CC7 明确是 Hashtable 哈希碰撞走 AbstractMap.equals，不是 TiedMapEntry 链；
  - CC2/CC4 明确需 commons-collections4 4.0、TemplatesImpl 字节码；
  - PHP __wakeup 绕过仅适用于 PHP5 < 5.6.25、PHP7 < 7.0.10。
- 仍需注意：Java 各链的可用性受具体 JDK 小版本、补丁、classpath 冲突、JEP 290 filter 影响；
  本批给的是“链结构与判据”，不要不经验证就直接打生产/未知版本。

## 合并

- ctf_kb：2041 → **2069**（+28；tech 135 → 163；web 219 → 247）
- embeddings：+28 行（离线推理，1024 维）；meta count / kb_sha256 / index_sha256 / entry_doc_hashes 已更新
- 备份：`data/knowledge/*.bak-20261225-gadget`
- 生效条件：当前 DSH 进程内存仍是旧的 2041 条（且 8090 未起），需要重启 DSH + 面板启动 embedding 才 live 生效

## 离线检索抽查（同一模型，未起服务）

| query | top1 | 前 3 |
|---|---|---|
| Java 反序列化 CC6 TiedMapEntry LazyMap HashSet | `tech:java-deser-cc6` 0.755 | cc7 0.676 / cc5 0.619 |
| CC2 PriorityQueue TransformingComparator TemplatesImpl | `tech:java-deser-cc2` 0.685 | cc4 0.667 / cb1 0.636 |
| CommonsBeanutils1 BeanComparator outputProperties | `tech:java-deser-commonsbeanutils1` 0.669 | cc2 / cc4 |
| URLDNS DNSLog | `tech:java-deser-urldns` 0.715 | CVE-2023-26464 / selection |
| JRMPClient JRMPListener UnicastRef | `tech:java-deser-jrmpclient` 0.604 | 其他 docs |
| Shiro rememberMe AES 默认密钥 | `tech:java-deser-shiro-rememberme` 0.723 | 其他 docs |
| Fastjson autoType @type TemplatesImpl | `tech:java-deser-fastjson-autotype` 0.734 | ctfskill / JNDI |
| PHP __wakeup 绕过 CVE-2016-7124 | `tech:php-deser-wakeup-bypass` 0.671 | property-syntax / php-pop |
| PHPGGC Laravel RCE gadget chain | `tech:php-deser-laravel` 0.604 | Monolog / ThinkPHP / Drupal / phpggc |
| ThinkPHP 反序列化 RCE 链 | `tech:php-deser-thinkphp` 0.606 | serializable-custom / WP / php-pop |
| PHP phar 反序列化 | `tech:php-phar-deserialization` 0.676（已有卡） | php-pop / phpggc |
| PHP session 反序列化 | `tech:php-session-deserialization` 0.718（已有卡） | lfi-log-poisoning / Web3_ezphp |

## 缺口

- Java 链路只做了 CC 族 + CB1 + 纯 JDK 链 + Shiro/Fastjson/JNDI；Spring1/2、Groovy1、Hibernate1/2、
  ROME、BeanShell、Clojure 只进了选型卡，未单卡展开（这些更依赖版本/公开 payload，建议后续有真实环境再补）。
- PHP 的 Laravel/ThinkPHP/Symfony/Monolog/Drupal 以“版本/向量/phpggc 用法”为主，没有逐条拆内部类；
  如需逐个框架内部类链（如 Laravel RCE1 的 PendingBroadcast→Faker→...），需按具体版本再补。
- 8090 未起，未做 live `baton_fingerprint_match` 验证；离线同模型检查：Java 7 条抽查的 top1 全部命中对应新卡；PHP 的 wakeup/ThinkPHP 命中新卡，PHPGGC 查询因包含 Laravel 而由 `php-deser-laravel` 排 top1（phpggc 卡 top5），phar/session 仍由已有卡命中。
