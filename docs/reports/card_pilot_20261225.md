# 指纹层「技法卡」试点 — 2026-12-25

## 新增 2 张卡（data/knowledge/ctf_kb.jsonl 末尾）
1. tech:php-open-basedir-gconv-iconv — PHP open_basedir 绕过：GCONV_PATH + iconv 流过滤器
2. tech:php-no-alnum-rce-bitwise — PHP 无字母数字 RCE：高字节未定义常量取反 + 数组下标取首字符

索引已增量追加 2 条向量（1957 → 1959）；embeddings.meta.json count/kb_sha256/index_sha256/entry_doc_hashes 已同步。
备份：*.bak-20261225-cardpilot

## 3c0f 原 query 的 top1 变化（用 buildQueryText 后的精确 query，文档向量用 raw build_kb_text）
- 13:37:20 query: 旧 top1 0.4838 wp:HKCERTCTF2025Quals-upload-7cff63e9 → 新 top1 0.5868 tech:php-no-alnum-rce-bitwise
- 13:52:50 query: 旧 top1 0.4393 ctfwiki:web/php/php → 新 top1 0.5085 tech:php-open-basedir-gconv-iconv
- 短 query 1 "PHP open_basedir bypass GCONV_PATH iconv..." 0.777 (新卡) vs 旧 top1 0.529
- 短 query 2 "PHP 无字母数字 无参数 RCE..." 0.617 vs 旧 top1 0.408
