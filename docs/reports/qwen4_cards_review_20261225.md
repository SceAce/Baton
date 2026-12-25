# qwen4-35B 技法卡批量（2026-12-25）— 自审

## 产出
- `qwen4_cards_20261225.json`: 12 张（PHP Web 专项，首轮）
  - 其中 tech:php-preg-replace-recursive-no-param-rce 首稿把 preg_replace /e 写错，已让 qwen4 重写并人工核对（递归 (?R) 无参数 RCE）。
- `qwen4_cards_batch2_20261225.json`: 50 张（web 15 / crypto 15 / misc 10 / pwn 6 / rev 4）
  - 50/50 生成成功（原 41 + 重试 9）；重试：web-graphql, crypto-rsa-wiener, crypto-padding-oracle, crypto-aes-ecb-atomic,
    crypto-dh-attacks, misc-zip-pseudo-encryption, pwn-stack-canary, pwn-srop, pwn-seccomp-bypass。
- `qwen4_cards_all_20261225.json`: 62 张合并候选（待入库同批已写入 ctf_kb）
- 模型 qwen4-35b-a3b-gsq-rco-iq3_xxs，本地 127.0.0.1:8080/v1；temperature 0.2

## 自审修复
- tech:web-ssrf: 169.256.169.254 -> 169.254.169.254 (4 处)
- source 清理: 列表取首个URL、带 ; 的取第一个、9 张占位来源补 PHP/OWASP/ctf-wiki URL
- 静态校验: 62/62 必填字段齐全; id 唯一且不撞旧库; source 全部 http(s); 无 CVE 号; 无 169.256
- 统计: summary 55~260 字 (avg 114)；keywords ≤20; fingerprints ≤5；62/62 build_kb_text ≤800

## 合并
- ctf_kb: 1959 -> 2021 条（+62；tech: 53 -> 115）
- embeddings: +62 行；meta count/hash/doc_hashes 已更新。
- 备份 data/knowledge/*.bak-20261225-batch2
- 重启后生效（本轮没重启→DSH 内存仍 1959）

## 效果抽查（用新矩阵离线算，非 DSH live）
- 3c0f q0: top1 tech:php-preg-replace-recursive-no-param-rce 0.718; top2 no-alnum 0.587
- 3c0f q1: top1 tech:php-disable-functions-bypass-overview 0.555 / top2 open-basedir-overview 0.553 / top3 gconv 0.508（2 张 overview 已人工补 GCONV_PATH 指向，top3 有精确卡）
- 50 个 topic 描述查询: top1 sees target 21/50; top3 43/50 (other hits are same-topic wiki/skill docs)
- CTF2DEC 25 原 query: top1 16/25 不变；9 个变（→tech:*相关卡，均为同族）。50 topic 描述查询 top1 target 21/50, top3 43/50（其余为同主题 wiki/skill 文档）

## 追加 batch3（18:25）
- qwen4_cards_batch3_20261225.json: 20 张（forensics 5 / misc 4 / android 2 / blockchain 2 / ai-ml 2 / osint 2 / rev 1 / crypto 1）
- 18 首轮成功 + 2 重试成功（forensics-browser-history, misc-bashjail）
- 修正: 7 张 source 列表取首 URL；category 'rev' -> 'reverse'（6 张）后重嵌。
- 最终: ctf_kb 2041 条；tech 135；embeddings 2041 行；meta count/hash 校验 True。
- 自审结论: 82/82 qwen4 卡必填齐全、id 唯一、无 CVE 编造、无非法 IPv4；逐条读 summary 未发现明显硬错。
