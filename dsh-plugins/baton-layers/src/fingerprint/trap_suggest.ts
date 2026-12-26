/**
 * Evidence → symptom trap suggestion.
 *
 * Trap cards (`tech_kind === 'trap'`) retrieve well when the query already
 * names the failure symptom ("fuzz 扫不到", "伪加密", "padding oracle"), but
 * concrete evidence ("checksec No RELRO", "Dangerous RSA n e=3 c", "voip pcap")
 * usually ranks a legacy technique first. This module maps an evidence-shaped
 * query to a domain-scoped symptom query that the fingerprint service can run
 * as a *supplementary* retrieval, without touching the primary ranking.
 *
 * It is deliberately pure (no I/O, no KB access) so the mapping is unit
 * testable and cheap to call from both `matchText` and `matchMaterial`.
 */
import type { FingerprintCandidate, FingerprintConfig, FingerprintInput } from '../types.ts'

export type TrapDomain = 'web' | 'pwn' | 'reverse' | 'crypto' | 'misc' | 'forensics'

export interface TrapSignalRule {
  pattern: RegExp
  label: string
  weight: number
}

export interface TrapSuggestion {
  domain: TrapDomain
  /** Reusable symptom-focused query for the detected domain (`trap_query`). */
  query: string
  /** Evidence signals that selected the domain. */
  evidence: string[]
  /** Obvious trap symptoms already present in the original query. */
  symptoms: string[]
  /** False when the query already states a trap symptom; no second call needed. */
  shouldSupplement: boolean
  skipReason?: 'symptom_present'
}

/**
 * Domain symptom queries. They intentionally mix the failure symptom with the
 * distinctive terms of the domain trap card (see the `tech:trap-*` entries) so
 * a single extra retrieval lands on the right trap card across evidence shapes.
 */
export const TRAP_DOMAIN_QUERIES: Record<TrapDomain, string> = {
  pwn: 'checksec ldd 静态链接 误导 seccomp gdb 失败 工具说没有',
  reverse: 'strings 找不到 flag UTF-16 UPX 反汇编不对 覆盖层',
  forensics: 'pcap 非标准端口 zip 伪加密 隐藏数据 文件尾部',
  crypto: 'RSA 小指数 共模 填充 oracle 没反应 编码 nonce 复用 随机数 工具没有结果 格 LLL',
  misc: '图片 隐写 zsteg 没有结果 音频 频谱 文件拼接',
  web: 'fuzz 扫不到 备份 www.zip 软404 二进制 200',
}

/** Default time budget for the single supplementary retrieval. */
export const DEFAULT_TRAP_TIMEOUT_MS = 8_000
/** Never wait longer than this for the supplement even if config timeout is huge. */
export const MAX_TRAP_TIMEOUT_MS = 8_000
export const MIN_TRAP_TIMEOUT_MS = 50

/** How many semantic/keyword hits to request for the trap pass before filtering. */
export const TRAP_POOL_SIZE = 32
/** Max trap cards returned in `trap_candidates`. */
export const TRAP_MAX_CANDIDATES = 3
/** Max evidence characters appended to the symptom query. */
export const TRAP_EVIDENCE_MAX_CHARS = 240
/** Max characters scanned when detecting the domain. */
export const TRAP_DETECT_MAX_CHARS = 1600
/** Minimum weighted evidence score needed to pick a domain. */
export const MIN_TRAP_DOMAIN_SCORE = 2

/** Domain priority only breaks exact score ties (e.g. "RSA 逆向"). */
const DOMAIN_PRIORITY: TrapDomain[] = ['pwn', 'crypto', 'web', 'forensics', 'misc', 'reverse']

const DOMAIN_RULES: Record<TrapDomain, TrapSignalRule[]> = {
  pwn: [
    { pattern: /checksec/i, label: 'checksec', weight: 3 },
    { pattern: /\bldd\b/i, label: 'ldd', weight: 3 },
    { pattern: /callsystem/i, label: 'callsystem', weight: 3 },
    { pattern: /\bwin\b/i, label: 'win', weight: 2 },
    { pattern: /seccomp/i, label: 'seccomp', weight: 3 },
    { pattern: /ROPgadget|one_gadget|pwntools|patchelf/i, label: 'pwn-tooling', weight: 2 },
    { pattern: /ret2(?:text|libc|sys|dl|rop|csu)|srop\b|\brop\b|gadget/i, label: 'rop', weight: 2 },
    {
      pattern: /栈溢出|堆溢出|格式化字符串|tcache|fastbin|unsorted\s*bin|house\s*of|off[- ]by[- ]one|\buaf\b|heap\s*(?:overflow|exploit)/i,
      label: 'pwn-vuln',
      weight: 3,
    },
    { pattern: /无\s*relro|relro|canary|\bpie\b|\bnx\b/i, label: 'binary-protections', weight: 2 },
    { pattern: /静态链接|stripped|libc\s*(?:版本|泄露|基址)|本地通远程不通|远程不通/i, label: 'linkage', weight: 2 },
    { pattern: /readelf/i, label: 'readelf', weight: 3 },
    { pattern: /保护机制|保护检查|分诊|triage/i, label: 'triage', weight: 1 },
    { pattern: /\belf\b|可执行文件|二进制/i, label: 'elf', weight: 1 },
  ],
  reverse: [
    { pattern: /\bstrings\b/i, label: 'strings', weight: 3 },
    { pattern: /字符串/, label: 'strings-zh', weight: 2 },
    { pattern: /反汇编|disassembl|反编译|decompil/i, label: 'disassembly', weight: 3 },
    { pattern: /\bida\b|\bghidra\b|radare2|\brizin\b|objdump|dbg\b|x64dbg|ollydbg/i, label: 're-tooling', weight: 2 },
    { pattern: /utf-?16|utf-?32|宽字符|wide[\s-]*char/i, label: 'encoding', weight: 3 },
    { pattern: /\bupx\b/i, label: 'upx', weight: 3 },
    { pattern: /\bsmc\b|自修改|self[\s-]*modifying/i, label: 'smc', weight: 3 },
    {
      pattern: /加壳|脱壳|反调试|anti[\s-]*debug|overlay|覆盖层|内嵌\s*(?:zip|归档)|固件|firmware|obfusc|混淆/i,
      label: 'packing',
      weight: 2,
    },
    { pattern: /逆向|reversing|\breverse\b/i, label: 'reverse', weight: 3 },
    { pattern: /\bangr\b|符号执行|symbolic\s*execution/i, label: 'symbolic', weight: 2 },
    { pattern: /android|\bapk\b|\bdex\b|\bwasm\b|pyinstaller|\bpyc\b/i, label: 'platform', weight: 2 },
    { pattern: /stripped|去符号|无符号/i, label: 'stripped', weight: 2 },
    { pattern: /\belf\b|二进制|可执行文件/i, label: 'binary', weight: 1 },
  ],
  crypto: [
    { pattern: /\brsa\b/i, label: 'rsa', weight: 3 },
    { pattern: /\bn\s*=\s*\d{2,}/i, label: 'rsa-n', weight: 2 },
    { pattern: /\be\s*=\s*(?:3|65537)\b/i, label: 'rsa-e', weight: 2 },
    { pattern: /oracle|padding\s*oracle|填充\s*oracle/i, label: 'oracle', weight: 3 },
    { pattern: /padding|填充|pkcs/i, label: 'padding', weight: 2 },
    { pattern: /\baes\b|\bdes\b|\bcbc\b|\becb\b|\bgcm\b|\bctr\b|分组密码|流密码|block\s*cipher/i, label: 'cipher', weight: 2 },
    { pattern: /\bnonce\b|\biv\b|初始化向量/i, label: 'nonce', weight: 2 },
    { pattern: /\becc\b|ecdsa|椭圆曲线|离散对数/i, label: 'ecc', weight: 2 },
    {
      pattern: /lattice|\blll\b|\bhnp\b|\blwe\b|coppersmith|小指数|共模|wiener|boneh|hastad|格(?:攻击|约简|基|密码)/i,
      label: 'lattice-rsa',
      weight: 2,
    },
    { pattern: /prng|随机数|mt19937|\blcg\b|种子|\bseed\b/i, label: 'prng', weight: 2 },
    { pattern: /侧信道|side[\s-]*channel|计时攻击|timing/i, label: 'side-channel', weight: 2 },
    { pattern: /\bhash\b|哈希|md5|sha1|sha256|长度扩展/i, label: 'hash', weight: 2 },
    { pattern: /\bcrypto\b|密码学/i, label: 'crypto', weight: 2 },
    { pattern: /加密|解密|密文|明文|密钥/i, label: 'cipher-generic', weight: 1 },
    { pattern: /base64|base32|\bhex\b|异或|\bxor\b|编码|encoding|unicode|utf-?8/i, label: 'encoding', weight: 1 },
    { pattern: /古典密码|凯撒|维吉尼亚|仿射|栅栏|培根/i, label: 'classical', weight: 2 },
  ],
  forensics: [
    {
      pattern: /\bpcap(?:ng)?\b|\.pcap|流量|抓包|wireshark|tshark|tcpdump|网络取证|network\s*forensic/i,
      label: 'pcap',
      weight: 3,
    },
    { pattern: /伪加密|pseudo[\s-]*encrypt/i, label: 'pseudo-encryption', weight: 3 },
    {
      pattern: /内存镜像|磁盘镜像|镜像文件|镜像取证|memory\s*dump|\.dmp\b|\.vmem\b|volatility|foremost|carving|文件尾部|文件尾|隐藏分区|事件日志|event\s*log|注册表|registry|\busb\b/i,
      label: 'forensics-artifact',
      weight: 3,
    },
    { pattern: /镜像|磁盘映像|数据恢复|恢复文件/i, label: 'image', weight: 2 },
    { pattern: /取证|forensic|时间线|timeline/i, label: 'forensics', weight: 2 },
    { pattern: /日志|\.evtx|系统日志|访问日志|\blog\b/i, label: 'log', weight: 2 },
    {
      pattern: /exif|元数据|文件末尾|追加数据|归档注释|zip\s*注释/i,
      label: 'archive-meta',
      weight: 2,
    },
  ],
  misc: [
    { pattern: /zsteg|steghide|outguess|\blsb\b|隐写|stego|steganography/i, label: 'stego', weight: 3 },
    { pattern: /音频|频谱|摩码|摩斯|摩尔斯|\baudio\b|\bwav\b|\bmp3\b|spectrum|声波/i, label: 'audio', weight: 3 },
    { pattern: /图片|图像|\bpng\b|\bjpe?g\b|\bgif\b|\bbmp\b|\bwebp\b/i, label: 'image', weight: 2 },
    { pattern: /二维码|\bqr\b|条形码/i, label: 'qr', weight: 2 },
    { pattern: /文件拼接|拼接|压缩包嵌套|嵌套压缩|压缩包|嵌套归档/i, label: 'archive-nesting', weight: 2 },
    { pattern: /\bzip\b|\brar\b|\b7z\b/i, label: 'archive', weight: 2 },
    { pattern: /元数据|exiftool|metadata/i, label: 'metadata', weight: 2 },
    { pattern: /杂项|\bmisc\b/i, label: 'misc', weight: 1 },
    { pattern: /视频|\bvideo\b|\bmp4\b/i, label: 'video', weight: 2 },
  ],
  web: [
    {
      pattern: /www\.zip|backup\.zip|www\.tar|source\.zip|源码泄露|源码审计|源码|备份文件|备份|soft[\s-]*404|软\s*404|目录扫描|\bdirsearch\b|\bgobuster\b|\bffuf\b|\bferoxbuster\b|\bdirb\b|robots\.txt|\.git\/head|\.env\b/i,
      label: 'web-recon',
      weight: 3,
    },
    {
      pattern: /thinkphp|laravel|\bphp\b|\bjsp\b|asp\.net|spring|shiro|fastjson|struts|django|flask|express|node\.js|tomcat|weblogic|wordpress/i,
      label: 'web-framework',
      weight: 2,
    },
    {
      pattern: /sql\s*注入|\bsqli\b|\bxss\b|\bssrf\b|\bcsrf\b|文件上传|任意文件|命令执行|\brce\b|反序列化|deserial|模板注入|\bssti\b|\bjwt\b|\boauth\b|路径穿越|目录穿越/i,
      label: 'web-vuln',
      weight: 2,
    },
    {
      pattern: /\bweb\b|网站|网页|登录页|登录|路由|接口|后台/i,
      label: 'web-generic',
      weight: 2,
    },
    { pattern: /\bhttp\b|\burl\b|域名|子域名/i, label: 'web-weak', weight: 1 },
    { pattern: /\bfuzz\b|模糊测试|字典|wordlist/i, label: 'fuzz', weight: 2 },
  ],
}

/**
 * Symptoms that already make a query trap-shaped. When one is present the
 * primary retrieval is expected to surface the trap card, so the extra call is
 * skipped (the derived `trap_query` is still reported as a suggestion).
 */
const SYMPTOM_RULES: Array<{ pattern: RegExp; label: string }> = [
  { pattern: /软\s*404|soft[\s-]*404/i, label: 'soft-404' },
  {
    pattern: /找不到|没找到|未找到|没有找到|看不到|无法看到|扫不到|扫不出|没扫到|没扫出|无结果|没有结果|没结果|空结果|空返回|结果为空|返回为空|无匹配|没有匹配|无输出|没有输出|空输出|no[\s_-]*match|not\s+found/i,
    label: 'empty-or-not-found',
  },
  { pattern: /被过滤|过滤(?:掉|了|误杀|后|默认)|误杀|被忽略|默认过滤|filtered[\s_-]*out/i, label: 'filtered' },
  { pattern: /退出码|非零退出|exit[\s_-]*(?:code|status)/i, label: 'exit-code' },
  {
    pattern: /工具(?:说|报告|报|显示|提示)?(?:没有|没|无)(?:结果|找到|匹配|输出)?|工具(?:没有|没)(?:结果|输出)|工具.{0,6}(?:失败|报错)/i,
    label: 'tool-says-no',
  },
  { pattern: /padding[\s_-]*oracle|填充\s*oracle/i, label: 'padding-oracle' },
  { pattern: /伪加密|pseudo[\s_-]*encrypt/i, label: 'pseudo-encryption' },
  { pattern: /\bzsteg\b/i, label: 'zsteg' },
  { pattern: /\bupx\b/i, label: 'upx' },
  { pattern: /strings?\s*(?:找不到|没找到|没有|无结果|无输出|没输出|miss)/i, label: 'strings-miss' },
  { pattern: /没反应|无响应|没回显|没有回显/i, label: 'no-response' },
  {
    pattern: /gdb\s*(?:失败|报错|无法|没有|不工作)|ROPgadget\s*(?:失败|报错|没有|无结果)|one_gadget\s*(?:失败|报错|没有|无结果)|seccomp-tools\s*(?:失败|报错|没有|无结果)|checksec\s*(?:失败|报错)|tshark\s*(?:失败|报错|没有|无结果)|volatility\s*(?:失败|报错)|binwalk\s*(?:失败|报错|没有|无结果)|反汇编(?:结果)?(?:不对|错误|失败|异常)|无法反汇编/i,
    label: 'tool-failure',
  },
]

function clipChars(text: string, maxChars: number): string {
  const chars = Array.from(text)
  if (chars.length <= maxChars) return text
  return `${chars.slice(0, Math.max(0, maxChars - 1)).join('')}…`
}

/** Domain evidence signals found in `text`, or undefined when none are strong enough. */
export function detectTrapDomain(
  text: string,
): { domain: TrapDomain; score: number; evidence: string[] } | undefined {
  const sample = clipChars((text ?? '').trim(), TRAP_DETECT_MAX_CHARS)
  if (!sample) return undefined
  const scored: Array<{ domain: TrapDomain; score: number; evidence: string[] }> = []
  for (const domain of DOMAIN_PRIORITY) {
    let score = 0
    const evidence: string[] = []
    for (const rule of DOMAIN_RULES[domain]) {
      if (!rule.pattern.test(sample)) continue
      score += rule.weight
      if (!evidence.includes(rule.label)) evidence.push(rule.label)
    }
    if (score >= MIN_TRAP_DOMAIN_SCORE) scored.push({ domain, score, evidence })
  }
  if (scored.length === 0) return undefined
  scored.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return DOMAIN_PRIORITY.indexOf(a.domain) - DOMAIN_PRIORITY.indexOf(b.domain)
  })
  return scored[0]
}

/** Obvious trap symptoms already stated in `text` (deduped by label). */
export function detectTrapSymptoms(text: string): string[] {
  const sample = clipChars((text ?? '').trim(), TRAP_DETECT_MAX_CHARS)
  if (!sample) return []
  const symptoms: string[] = []
  for (const rule of SYMPTOM_RULES) {
    if (rule.pattern.test(sample) && !symptoms.includes(rule.label)) symptoms.push(rule.label)
  }
  return symptoms
}

/**
 * Map a query to a domain symptom query. Returns undefined when the text
 * carries no usable domain evidence (nothing to supplement).
 */
export function suggestTrapQuery(text: string): TrapSuggestion | undefined {
  const sample = (text ?? '').trim()
  if (!sample) return undefined
  const detected = detectTrapDomain(sample)
  if (!detected) return undefined
  const symptoms = detectTrapSymptoms(sample)
  const suggestion: TrapSuggestion = {
    domain: detected.domain,
    query: TRAP_DOMAIN_QUERIES[detected.domain],
    evidence: detected.evidence,
    symptoms,
    shouldSupplement: symptoms.length === 0,
  }
  if (symptoms.length > 0) suggestion.skipReason = 'symptom_present'
  return suggestion
}

/**
 * Merge the symptom query with a bounded snippet of the original evidence.
 * Symptom terms stay first so the embedding's 320-token window never drops
 * them when the evidence is long.
 */
export function mergeTrapQuery(
  symptomQuery: string,
  evidence: string,
  maxEvidenceChars = TRAP_EVIDENCE_MAX_CHARS,
): string {
  const query = (symptomQuery ?? '').trim()
  const cleanEvidence = (evidence ?? '').replace(/\s+/g, ' ').trim()
  if (!cleanEvidence) return query
  const clipped = clipChars(cleanEvidence, Math.max(1, maxEvidenceChars))
  return `${query}\n证据线索: ${clipped}`
}

/**
 * Collect the evidence-bearing text of a material query for domain detection
 * and for the supplementary query's evidence tail. Clue/notes are kept first
 * (most salient), followed by filenames/probe strings; free-form content is
 * only included when `includeContent` is true (privacy: embedding mode only
 * shares content when the caller allowed it).
 */
export function collectMaterialEvidence(
  input: FingerprintInput,
  options: { includeContent?: boolean } = {},
): string {
  const parts: string[] = []
  const add = (value: unknown): void => {
    if (typeof value !== 'string') return
    const trimmed = value.trim()
    if (trimmed && !parts.includes(trimmed)) parts.push(trimmed)
  }
  add(input.text)
  const probe = input.probe as Record<string, unknown> | undefined
  if (probe && typeof probe === 'object') {
    if (Array.isArray(probe.notes)) for (const item of probe.notes) add(item)
    else add(probe.notes)
    for (const [key, value] of Object.entries(probe)) {
      if (key === 'notes' || key === 'filename' || key === 'extension' || key === 'mime' || key === 'kind') continue
      if (typeof value === 'string') add(value)
      else if (Array.isArray(value)) for (const item of value) add(item)
    }
  }
  add(input.filename)
  add(input.kind)
  if (probe && typeof probe === 'object') {
    add(probe.extension)
    add(probe.mime)
  }
  if (options.includeContent && typeof input.local_text === 'string') {
    add(clipChars(input.local_text, 800))
  }
  return clipChars(parts.join('\n'), TRAP_DETECT_MAX_CHARS)
}

/** True when a candidate is a trap card (the only kind allowed into `trap_candidates`). */
export function isTrapCandidate(candidate: FingerprintCandidate): boolean {
  return candidate.tech_kind === 'trap'
}

/**
 * Filter a supplementary retrieval down to deduped trap cards, best score
 * first, without repeating anything already present in the primary ranking.
 */
export function selectTrapCandidates(
  candidates: readonly FingerprintCandidate[],
  options: { excludeIds?: Iterable<string>; limit?: number } = {},
): FingerprintCandidate[] {
  const limit = Math.max(0, options.limit ?? TRAP_MAX_CANDIDATES)
  if (limit === 0) return []
  const excluded = new Set(options.excludeIds ?? [])
  const seen = new Set<string>()
  const sorted = [...candidates].sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  const picked: FingerprintCandidate[] = []
  for (const candidate of sorted) {
    if (!isTrapCandidate(candidate)) continue
    if (seen.has(candidate.kb_id) || excluded.has(candidate.kb_id)) continue
    seen.add(candidate.kb_id)
    picked.push(candidate)
    if (picked.length >= limit) break
  }
  return picked
}

/** Time budget for one supplementary retrieval (ms), bounded by MAX_TRAP_TIMEOUT_MS. */
export function trapTimeoutMs(
  config: Pick<FingerprintConfig, 'trap_timeout_ms' | 'timeout_secs'>,
): number {
  const explicit = config.trap_timeout_ms
  if (typeof explicit === 'number' && Number.isFinite(explicit) && explicit > 0) {
    return Math.max(MIN_TRAP_TIMEOUT_MS, Math.min(MAX_TRAP_TIMEOUT_MS, Math.round(explicit)))
  }
  const baseSecs = Number.isFinite(config.timeout_secs) ? config.timeout_secs : 30
  const baseMs = Math.max(1, baseSecs) * 1000
  return Math.max(MIN_TRAP_TIMEOUT_MS, Math.min(MAX_TRAP_TIMEOUT_MS, Math.round(baseMs)))
}

/** Config for the supplementary call: larger candidate pool, bounded timeout. */
export function trapConfigFor(
  config: FingerprintConfig,
  timeoutMs = trapTimeoutMs(config),
): FingerprintConfig {
  const seconds = Math.max(1, Math.ceil(timeoutMs / 1000))
  return {
    ...config,
    max_candidates: Math.max(config.max_candidates, TRAP_POOL_SIZE),
    timeout_secs: Math.max(1, Math.min(Math.max(1, config.timeout_secs), seconds)),
  }
}
