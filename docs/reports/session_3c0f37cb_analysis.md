# session-3c0f37cb-8680-4388-b6d2-3dc05dd679d0 — Baton 层使用分析

- 工作目录：/home/sceace/Tmp/NSStest；开始 13:36:47，结束 13:56:34（≈19m47s）
- 任务：node4.anna.nssnode.cn:20501 Web 题（PHP 7.2.34 + 1523 个 disable_functions + open_basedir）
- 结果：解出 NSSCTF{[redacted]}
- 工具调用 91：bash 78, todo_write 2, job_output 2, write 2, present 1, baton_* 5
- Baton 调用：
  - 13:36:49 baton_fingerprint_status — ok，1957 entries，backend qwen3-embedding-0.6b
  - 13:37:20 baton_fingerprint_match #1 — top1 0.4838 wp:HKCERTCTF2025Quals-upload-7cff63e9（.htaccess 表达式注入），
    top2 0.4803 ctfwiki:web/php/php，top3 0.4405 wp:...renderme；agent 评语 “Fingerprint didn't hit closely”。644ms
  - 13:39:04 baton_dialogue_ask — 50.64s（organizer 12.09s qwen4-35b, reasoning 38.54s gpt-6.3-astra）；
    5 条 suggestion，全是“先分层验证/不要假设”的空泛建议；agent “cautious (as designed), not giving a solution”。非促成。
  - 13:52:50 baton_fingerprint_match #2 — top1 0.4393 ctfwiki:web/php/php, top2 0.4370 wp:...ezphp, top3 0.4119 wp:...UAF；684ms
  - 13:52:51 baton_search — 420ms，返回 HackTricks 的 disable_functions/open_basedir 页面（页面中无 gconv/iconv 字样）
  - 13:52:52 web_fetch 该 HackTricks 页 45KB；13:53:51 模型自己想到 GCONV_PATH + iconv → 13:55:48 得 flag
- 全量：baton 5 次占工具调用 5.5%，相关总耗时≈52.4s（占 4.4%）；无候选被采纳；指纹 top1 score 0.44–0.48
- KB 覆盖：ctf_kb 1957 条，category web 190（9.7%），cve 源 1122，pwn 1130；全文 'open_basedir' 0 条、'gconv' 0 条、
  'disable_functions' 1 条（未讲绕过）、'iconv' 2 条（php filter 链，不是 GCONV_PATH）
- 复测短 query：'PHP open_basedir bypass GCONV_PATH iconv stream filter' top1 0.5173 wp HKCERT renderme php filter chain；
  'PHP 无字母数字 无参数 RCE...' top1 0.4104 ctfskill server-side-exec-2；'PHP disable_functions bypass open_basedir bypass web challenge' top1 0.3937 — 均无关。
- DSH 重启后 8090 embedding 服务没自动起，baton_fingerprint_match 报"无法连接嵌入服务（网络错误）"；手动启动 serve_embeddings.py 后恢复（pid 818638）。
