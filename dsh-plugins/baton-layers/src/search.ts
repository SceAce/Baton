import type {
  ModelUsage,
  ModuleStatus,
  SearchConfig,
  SearchOutcome,
  SearchProvider,
  SearchRequest,
  SearchResult,
  SearchSource,
  SharePolicy,
} from './types.ts'
import { defaultSharePolicy, sanitizeQuery, sanitizeText } from './privacy.ts'
import {
  DEFAULT_SEARCH_EVENT_TERMS,
  rewriteSearchQuery,
  type SearchQueryPlan,
} from './search_query.ts'
import { charCount, elapsedMs, nonEmpty, truncateHard } from './util.ts'

const USER_AGENT = 'Baton/0.1'
const DEFAULT_TAVILY_BASE_URL = 'https://api.tavily.com'
const DEFAULT_BRAVE_BASE_URL = 'https://api.search.brave.com'
const DEFAULT_DUCKDUCKGO_BASE_URL = 'https://html.duckduckgo.com'
const DEFAULT_DEEPSEEK_BASE_URL = 'https://api.deepseek.com/v1'
const DEEPSEEK_COST_PER_CALL_USD = 0.00075
const TITLE_MAX_CHARS = 300
const SUMMARY_MAX_CHARS = 1200
const MAX_RAW_RESULTS = 200
const MAX_RESPONSE_BYTES = 4 * 1024 * 1024
const MAX_URL_CHARS = 4096
const PROVIDER_MAX_RESULTS_CAP = 20
const REDACTION_TOKENS = ['[REDACTED_SECRET]', '[REDACTED_PRIVATE]', '[REDACTED_CANDIDATE]']

export function resolveSearchKey(config: SearchConfig): string | undefined {
  const direct = nonEmpty(config.api_key)
  if (direct) return direct
  const envName = nonEmpty(config.api_key_env)
  if (!envName) return undefined
  const value = process.env[envName]?.trim()
  return value || undefined
}

export function parseSearchProvider(raw: string | undefined): SearchProvider | undefined {
  if (!raw || !raw.trim()) return undefined
  switch (raw.trim().toLowerCase()) {
    case 'searxng':
    case 'searx':
      return 'searxng'
    case 'tavily':
      return 'tavily'
    case 'brave':
      return 'brave'
    case 'duckduckgo':
    case 'ddg':
      return 'duckduckgo'
    case 'deepseek':
    case 'deep-seek':
    case 'deep_seek':
      return 'deepseek'
    default:
      return undefined
  }
}

export function defaultSearchConfig(): SearchConfig {
  return {
    timeout_secs: 15,
    max_results: 6,
    count: 10,
    need_content: false,
    rewrite_query: true,
    event_terms: [...DEFAULT_SEARCH_EVENT_TERMS],
  }
}

export function searchModeLabel(config: SearchConfig): string {
  return config.provider ?? 'unconfigured'
}

export function searchIsConfigured(config: SearchConfig): boolean {
  switch (config.provider) {
    case undefined:
      return false
    case 'searxng':
      return Boolean(nonEmpty(config.base_url))
    case 'tavily':
    case 'brave':
    case 'deepseek':
      return Boolean(resolveSearchKey(config))
    case 'duckduckgo':
      return true
  }
}

export function effectiveSearchBaseUrl(config: SearchConfig): string | undefined {
  const explicit = nonEmpty(config.base_url)
  if (explicit) return explicit
  switch (config.provider) {
    case 'tavily':
      return DEFAULT_TAVILY_BASE_URL
    case 'brave':
      return DEFAULT_BRAVE_BASE_URL
    case 'duckduckgo':
      return DEFAULT_DUCKDUCKGO_BASE_URL
    case 'deepseek':
      return DEFAULT_DEEPSEEK_BASE_URL
    default:
      return undefined
  }
}

export function unconfiguredSearchReason(config: SearchConfig): string {
  switch (config.provider) {
    case undefined:
      return '未指定搜索提供方'
    case 'searxng':
      return 'searxng 缺少 base_url'
    case 'tavily':
      return 'tavily 缺少 API key'
    case 'brave':
      return 'brave 缺少 API key'
    case 'deepseek':
      return 'deepseek 缺少 API key 或 api_key_env'
    case 'duckduckgo':
      return 'duckduckgo 搜索服务未就绪'
  }
}

export function providerEndpoint(base: string, provider: SearchProvider): string {
  const trimmed = base.trim()
  if (!trimmed) throw new SearchFailure('error', '搜索服务配置无效：base_url 为空')
  let url: URL
  try {
    url = new URL(trimmed)
  } catch {
    throw new SearchFailure('error', '搜索服务配置无效：base_url 不是有效的 http/https URL')
  }
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname) {
    throw new SearchFailure('error', '搜索服务配置无效：base_url 不是有效的 http/https URL')
  }
  url.search = ''
  url.hash = ''
  const current = url.pathname.replace(/\/+$/, '')
  let path: string
  switch (provider) {
    case 'searxng':
    case 'tavily':
      path = current.endsWith('/search') ? current : `${current}/search`
      break
    case 'brave':
      if (current.endsWith('/res/v1/web/search')) path = current
      else if (current.endsWith('/res/v1')) path = `${current}/web/search`
      else path = `${current}/res/v1/web/search`
      break
    case 'duckduckgo':
      path = current.endsWith('/html') ? `${current}/` : `${current}/html/`
      break
    case 'deepseek':
      if (current.endsWith('/tools/search')) path = current
      else if (current === '') {
        path = url.hostname.toLowerCase() === 'api.deepseek.com'
          ? '/v1/tools/search'
          : '/tools/search'
      } else path = `${current}/tools/search`
      break
  }
  url.pathname = path
  return url.toString()
}

class SearchFailure extends Error {
  status: ModuleStatus
  httpAttempted: boolean

  constructor(status: ModuleStatus, message: string) {
    super(message)
    this.name = 'SearchFailure'
    this.status = status
    this.httpAttempted = false
  }

  markHttp(): SearchFailure {
    this.httpAttempted = true
    return this
  }

  intoOutcome(provider: string, started: number): SearchOutcome {
    return {
      status: this.status,
      results: [],
      provider,
      error: this.message,
      duration_ms: elapsedMs(started),
      external_calls: this.httpAttempted ? 1 : 0,
    }
  }
}

function failure(status: ModuleStatus, message: string): SearchFailure {
  return new SearchFailure(status, message)
}

function searchHttpStatusMessage(provider: string, status: number): string {
  if (provider === 'deepseek') {
    if (status === 401) return '搜索服务鉴权失败（HTTP 401，请检查 API key）'
    if (status === 402) return '搜索服务额度不足或未开通（HTTP 402）'
    if (status === 429) return '搜索服务请求过于频繁或额度不足（HTTP 429）'
    if (status >= 500 && status <= 599) return `搜索服务暂时不可用（HTTP ${status}）`
  }
  return `搜索服务返回 HTTP ${status}`
}

function prepareSearchQuery(policy: SharePolicy, rawQuery: string): string {
  const sanitized = sanitizeQuery(policy, rawQuery)
  const trimmed = sanitized.trim()
  if (!trimmed || queryIsEffectivelyEmpty(trimmed)) {
    throw new Error('查询为空或已被安全策略完全脱敏')
  }
  return trimmed
}

export function queryIsEffectivelyEmpty(query: string): boolean {
  let rest = query
  for (const token of REDACTION_TOKENS) rest = rest.split(token).join(' ')
  const chars = Array.from(rest)
  let index = 0
  while (index < chars.length) {
    const ch = chars[index] as string
    if (!/[\p{L}\p{N}]/u.test(ch)) {
      index += 1
      continue
    }
    let end = index
    while (
      end < chars.length &&
      (/[\p{L}\p{N}]/u.test(chars[end] as string) || chars[end] === '_' || chars[end] === '-')
    ) {
      end += 1
    }
    let after = end
    while (after < chars.length && /\s/.test(chars[after] as string)) after += 1
    if (after < chars.length && chars[after] === '=') {
      index = after + 1
      continue
    }
    return false
  }
  return true
}

interface RawSearchResult {
  title: string
  url: string
  summary: string
  site_name?: string
  date?: string
  score?: number
}

function strField(item: Record<string, unknown>, name: string): string | undefined {
  const value = item[name]
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  return trimmed ? trimmed : undefined
}

function firstStrField(item: Record<string, unknown>, names: string[]): string | undefined {
  for (const name of names) {
    const value = strField(item, name)
    if (value !== undefined) return value
  }
  return undefined
}

function cleanExternalText(raw: string, maxChars: number): string {
  let out = ''
  let pendingSpace = false
  for (const ch of raw) {
    if (/\s|\p{Cc}/u.test(ch)) {
      if (out.length > 0) pendingSpace = true
    } else {
      if (pendingSpace) {
        out += ' '
        pendingSpace = false
      }
      out += ch
    }
  }
  return truncateHard(out, maxChars)
}

function isTrackingParam(name: string): boolean {
  const lower = name.toLowerCase()
  if (lower.startsWith('utm_')) return true
  return [
    'fbclid',
    'gclid',
    'dclid',
    'gbraid',
    'wbraid',
    'msclkid',
    'yclid',
    'twclid',
    'igshid',
    'mc_cid',
    'mc_eid',
    '_hsenc',
    '_hsmi',
    'mkt_tok',
    'ref_src',
    'ref_url',
    'spm',
    'scm',
    'vero_id',
    'wickedid',
    'oly_anon_id',
    'oly_enc_id',
    '_ga',
    '_gl',
    'srsltid',
  ].includes(lower)
}

export function normalizeResultUrl(raw: string): { original: string; canonical: string } | undefined {
  const original = raw.trim()
  if (!original || charCount(original) > MAX_URL_CHARS) return undefined
  if (/\s|\p{Cc}/u.test(original)) return undefined
  let parsed: URL
  try {
    parsed = new URL(original)
  } catch {
    return undefined
  }
  if (!['http:', 'https:'].includes(parsed.protocol) || !parsed.hostname) return undefined
  return { original, canonical: canonicalizeUrl(parsed) }
}

function canonicalizeUrl(input: URL): string {
  const url = new URL(input.toString())
  url.hash = ''
  if (url.hostname) url.hostname = url.hostname.toLowerCase()
  const kept: Array<[string, string]> = []
  for (const [name, value] of url.searchParams.entries()) {
    if (!isTrackingParam(name)) kept.push([name, value])
  }
  url.search = ''
  for (const [name, value] of kept) url.searchParams.append(name, value)
  const path = url.pathname
  const trimmed = path.replace(/\/+$/, '')
  url.pathname = trimmed === '' ? '/' : trimmed
  return url.toString()
}

function pushSummaryPart(parts: string[], candidate: string): void {
  const trimmed = candidate.trim()
  if (!trimmed) return
  if (parts.some(part => part === trimmed || part.includes(trimmed))) return
  for (let i = parts.length - 1; i >= 0; i -= 1) {
    const part = parts[i] as string
    if (trimmed.includes(part)) parts.splice(i, 1)
  }
  parts.push(trimmed)
}

function finalizeSummary(parts: string[]): string {
  return truncateHard(parts.join('\n'), SUMMARY_MAX_CHARS)
}

export function mergeSearchResults(raw: RawSearchResult[], maxResults: number): SearchResult[] {
  interface Merged {
    title: string
    url: string
    sources: SearchSource[]
    summaryParts: string[]
    site_name?: string
    date?: string
    score?: number
  }
  const merged: Merged[] = []
  const indexByCanonical = new Map<string, number>()
  for (const item of raw.slice(0, MAX_RAW_RESULTS)) {
    const normalized = normalizeResultUrl(item.url)
    if (!normalized) continue
    const cleanedTitle = cleanExternalText(item.title, TITLE_MAX_CHARS)
    const title = cleanedTitle || truncateHard(normalized.original, TITLE_MAX_CHARS)
    const summary = cleanExternalText(item.summary, SUMMARY_MAX_CHARS)
    const existingIndex = indexByCanonical.get(normalized.canonical)
    if (existingIndex !== undefined) {
      const entry = merged[existingIndex] as Merged
      if (summary) pushSummaryPart(entry.summaryParts, summary)
      if (!entry.sources.some(source => source.url === normalized.original && source.title === title)) {
        entry.sources.push({ title, url: normalized.original })
      }
    } else {
      indexByCanonical.set(normalized.canonical, merged.length)
      const entry: Merged = {
        title,
        url: normalized.original,
        sources: [{ title, url: normalized.original }],
        summaryParts: summary ? [summary] : [],
      }
      if (item.site_name !== undefined) entry.site_name = item.site_name
      if (item.date !== undefined) entry.date = item.date
      if (item.score !== undefined) entry.score = item.score
      merged.push(entry)
    }
  }
  return merged.slice(0, maxResults).map(entry => {
    const result: SearchResult = {
      title: entry.title,
      url: entry.url,
      summary: finalizeSummary(entry.summaryParts),
      sources: entry.sources,
    }
    if (entry.site_name !== undefined) result.site_name = entry.site_name
    if (entry.date !== undefined) result.date = entry.date
    if (entry.score !== undefined) result.score = entry.score
    return result
  })
}

// --- DuckDuckGo HTML parsing -------------------------------------------------

const ANCHOR_RE = /<a\b([^>]*)>([\s\S]*?)<\/a>/gi
const CLASS_ATTR_RE = /(?:^|\s)class\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i
const HREF_ATTR_RE = /(?:^|\s)href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i
const TAG_RE = /<[^>]*>/g
const ENTITY_RE = /&(#x?[0-9A-Fa-f]+|[A-Za-z]+);/g

function hasClass(attrs: string, className: string): boolean {
  let match: RegExpExecArray | null
  const re = new RegExp(CLASS_ATTR_RE.source, 'gi')
  while ((match = re.exec(attrs)) !== null) {
    const value = match[1] ?? match[2] ?? match[3] ?? ''
    if (value.split(/\s+/).includes(className)) return true
  }
  return false
}

function extractHref(attrs: string): string | undefined {
  const match = HREF_ATTR_RE.exec(attrs)
  return match ? (match[1] ?? match[2] ?? match[3]) : undefined
}

function decodeHtmlEntities(input: string): string {
  return input.replace(ENTITY_RE, (whole, entity: string) => {
    switch (entity) {
      case 'amp': return '&'
      case 'lt': return '<'
      case 'gt': return '>'
      case 'quot': return '"'
      case 'apos': return "'"
      case 'nbsp': return ' '
      default: {
        if (entity.startsWith('#x') || entity.startsWith('#X')) {
          const code = parseInt(entity.slice(2), 16)
          if (Number.isInteger(code) && code > 0 && code <= 0x10ffff) {
            try { return String.fromCodePoint(code) } catch { return whole }
          }
        } else if (entity.startsWith('#')) {
          const code = parseInt(entity.slice(1), 10)
          if (Number.isInteger(code) && code > 0 && code <= 0x10ffff) {
            try { return String.fromCodePoint(code) } catch { return whole }
          }
        }
        return whole
      }
    }
  })
}

function stripHtmlTags(html: string): string {
  return html.replace(TAG_RE, ' ')
}

function extractSnippetHtml(segment: string): string | undefined {
  const candidates: Array<[RegExp, string]> = [
    [ANCHOR_RE, 'result__snippet'],
    [/<td\b([^>]*)>([\s\S]*?)<\/td>/gi, 'result-snippet'],
    [/<div\b([^>]*)>([\s\S]*?)<\/div>/gi, 'result__snippet'],
    [/<span\b([^>]*)>([\s\S]*?)<\/span>/gi, 'result__snippet'],
  ]
  let best: { index: number; inner: string } | undefined
  for (const [regex, className] of candidates) {
    const re = new RegExp(regex.source, regex.flags)
    let match: RegExpExecArray | null
    while ((match = re.exec(segment)) !== null) {
      const attrs = match[1] ?? ''
      if (!hasClass(attrs, className)) continue
      const inner = match[2]
      if (inner === undefined) continue
      if (!best || match.index < best.index) best = { index: match.index, inner }
    }
  }
  return best?.inner
}

function decodeDuckDuckGoHref(rawHref: string): string | undefined {
  const href = decodeHtmlEntities(rawHref).trim()
  if (!href) return undefined
  const lower = href.toLowerCase()
  if (lower.startsWith('javascript:') || lower.startsWith('data:') || lower.startsWith('vbscript:')) {
    return undefined
  }
  const absolute = href.startsWith('//')
    ? `https:${href}`
    : href.startsWith('/')
      ? `https://duckduckgo.com${href}`
      : href
  let parsed: URL
  try {
    parsed = new URL(absolute)
  } catch {
    return undefined
  }
  if (!['http:', 'https:'].includes(parsed.protocol) || !parsed.hostname) return undefined
  const host = parsed.hostname.toLowerCase()
  const isDdg = host === 'duckduckgo.com' || host.endsWith('.duckduckgo.com')
  if (isDdg && (parsed.pathname === '/l' || parsed.pathname.startsWith('/l/'))) {
    const uddg = parsed.searchParams.get('uddg')
    if (!uddg || !uddg.trim()) return undefined
    const target = uddg.trim()
    const targetAbsolute = target.startsWith('//') ? `https:${target}` : target
    try {
      const targetUrl = new URL(targetAbsolute)
      if (['http:', 'https:'].includes(targetUrl.protocol) && targetUrl.hostname) {
        return targetAbsolute
      }
    } catch {
      // fall through
    }
    return undefined
  }
  return absolute
}

function classifyDuckDuckGoEmptyPage(html: string): RawSearchResult[] {
  const trimmed = html.trim()
  if (!trimmed) throw failure('error', 'DuckDuckGo 返回了空响应')
  const lower = trimmed.toLowerCase()
  const challengeMarkers = [
    'bots use duckduckgo',
    'challenge to confirm',
    'if this error persists',
    'unusual traffic',
    'anomaly detected',
  ]
  if (challengeMarkers.some(marker => lower.includes(marker))) {
    throw failure('error', 'DuckDuckGo 返回了反爬挑战页，无法解析搜索结果')
  }
  if (lower.includes('no results')) return []
  if (lower.includes('<html') || lower.includes('<!doctype')) {
    throw failure('error', 'DuckDuckGo 返回了无法解析的页面（可能被反爬拦截或页面结构已变更）')
  }
  throw failure('error', 'DuckDuckGo 返回了无法识别的内容')
}

export function parseDuckDuckGoHtml(html: string): RawSearchResult[] {
  const anchors: Array<{ start: number; end: number; href: string; inner: string }> = []
  const re = new RegExp(ANCHOR_RE.source, ANCHOR_RE.flags)
  let match: RegExpExecArray | null
  while ((match = re.exec(html)) !== null) {
    const whole = match[0]
    const attrs = match[1] ?? ''
    if (!hasClass(attrs, 'result__a')) continue
    const href = extractHref(attrs)
    if (href === undefined) continue
    anchors.push({
      start: match.index,
      end: match.index + whole.length,
      href,
      inner: match[2] ?? '',
    })
    if (anchors.length >= MAX_RAW_RESULTS) break
  }
  if (anchors.length === 0) return classifyDuckDuckGoEmptyPage(html)
  const raw: RawSearchResult[] = []
  anchors.forEach((anchor, index) => {
    const segmentEnd = anchors[index + 1]?.start ?? html.length
    const segment = html.slice(anchor.end, segmentEnd)
    const title = decodeHtmlEntities(stripHtmlTags(anchor.inner))
    const snippet = extractSnippetHtml(segment)
    const summary = snippet ? decodeHtmlEntities(stripHtmlTags(snippet)) : ''
    const url = decodeDuckDuckGoHref(anchor.href)
    if (url) raw.push({ title, url, summary })
  })
  return raw
}

// --- Search service ----------------------------------------------------------

export class SearchService {
  private config: SearchConfig

  constructor(config: SearchConfig) {
    this.config = { ...config }
  }

  reconfigure(config: SearchConfig): void {
    this.config = { ...config }
  }

  getConfig(): SearchConfig {
    return { ...this.config }
  }

  providerName(): string {
    return searchModeLabel(this.config)
  }

  isConfigured(): boolean {
    return searchIsConfigured(this.config)
  }

  private async executeRequest(
    provider: SearchProvider,
    url: string,
    init: RequestInit,
    timeoutSecs: number,
  ): Promise<Buffer> {
    let response: Response
    try {
      response = await fetch(url, {
        ...init,
        redirect: 'error',
        signal: AbortSignal.timeout(timeoutSecs * 1000),
      })
    } catch (error) {
      if (error instanceof Error && (error.name === 'AbortError' || error.name === 'TimeoutError')) {
        throw failure('timeout', '搜索服务请求超时').markHttp()
      }
      const code = (error as { cause?: { code?: string } }).cause?.code
      if (code === 'ECONNREFUSED') throw failure('error', '无法连接到搜索服务').markHttp()
      throw failure('error', '搜索服务请求失败').markHttp()
    }
    if (!response.ok) {
      throw failure('error', searchHttpStatusMessage(provider, response.status)).markHttp()
    }
    try {
      const buffer = Buffer.from(await response.arrayBuffer())
      if (buffer.byteLength > MAX_RESPONSE_BYTES) {
        throw failure('error', '搜索服务响应体过大').markHttp()
      }
      return buffer
    } catch (error) {
      if (error instanceof SearchFailure) throw error
      if (error instanceof Error && (error.name === 'AbortError' || error.name === 'TimeoutError')) {
        throw failure('timeout', '搜索服务请求超时').markHttp()
      }
      throw failure('error', '读取搜索服务响应失败').markHttp()
    }
  }

  private parseJsonBody(bytes: Buffer): unknown {
    try {
      return JSON.parse(bytes.toString('utf8'))
    } catch {
      throw failure('error', '搜索服务响应不是有效的 JSON').markHttp()
    }
  }

  private resultsArray(value: unknown, field: string, label: string): unknown[] {
    if (typeof value !== 'object' || value === null) {
      throw failure('error', `搜索服务响应格式不符合预期：缺少 ${label} 数组`).markHttp()
    }
    const record = value as Record<string, unknown>
    const arr = record[field]
    if (!Array.isArray(arr)) {
      throw failure('error', `搜索服务响应格式不符合预期：缺少 ${label} 数组`).markHttp()
    }
    return arr
  }

  private async execute(
    provider: SearchProvider,
    query: string,
    policy: SharePolicy,
    timeoutSecs: number,
    fallbackOriQuestion?: string,
  ): Promise<RawSearchResult[]> {
    const base = effectiveSearchBaseUrl(this.config)
    if (!base) throw failure('error', '搜索服务配置无效：缺少 base_url')
    switch (provider) {
      case 'searxng': {
        const endpoint = new URL(providerEndpoint(base, provider))
        endpoint.searchParams.set('q', query)
        endpoint.searchParams.set('format', 'json')
        const body = await this.executeRequest(
          provider,
          endpoint.toString(),
          { method: 'GET', headers: { accept: 'application/json', 'user-agent': USER_AGENT } },
          timeoutSecs,
        )
        const value = this.parseJsonBody(body)
        const items = this.resultsArray(value, 'results', 'results')
        const raw: RawSearchResult[] = []
        for (const item of items) {
          if (typeof item !== 'object' || item === null) continue
          const record = item as Record<string, unknown>
          const url = strField(record, 'url')
          if (!url) continue
          raw.push({
            title: strField(record, 'title') ?? '',
            url,
            summary: strField(record, 'content') ?? strField(record, 'snippet') ?? '',
          })
        }
        return raw
      }
      case 'tavily': {
        const endpoint = providerEndpoint(base, provider)
        const apiKey = resolveSearchKey(this.config)
        if (!apiKey) throw failure('error', '搜索服务未配置：tavily 缺少 API key')
        const body = await this.executeRequest(
          provider,
          endpoint,
          {
            method: 'POST',
            headers: {
              accept: 'application/json',
              'content-type': 'application/json',
              authorization: `Bearer ${apiKey}`,
              'user-agent': USER_AGENT,
            },
            body: JSON.stringify({
              api_key: apiKey,
              query,
              max_results: Math.min(PROVIDER_MAX_RESULTS_CAP, Math.max(1, this.config.max_results)),
              search_depth: 'basic',
            }),
          },
          timeoutSecs,
        )
        const value = this.parseJsonBody(body)
        const items = this.resultsArray(value, 'results', 'results')
        const raw: RawSearchResult[] = []
        for (const item of items) {
          if (typeof item !== 'object' || item === null) continue
          const record = item as Record<string, unknown>
          const url = strField(record, 'url')
          if (!url) continue
          raw.push({
            title: strField(record, 'title') ?? '',
            url,
            summary: strField(record, 'content') ?? '',
          })
        }
        return raw
      }
      case 'brave': {
        const endpoint = new URL(providerEndpoint(base, provider))
        endpoint.searchParams.set('q', query)
        endpoint.searchParams.set(
          'count',
          String(Math.min(PROVIDER_MAX_RESULTS_CAP, Math.max(1, this.config.max_results))),
        )
        const apiKey = resolveSearchKey(this.config)
        if (!apiKey) throw failure('error', '搜索服务未配置：brave 缺少 API key')
        const body = await this.executeRequest(
          provider,
          endpoint.toString(),
          {
            method: 'GET',
            headers: {
              accept: 'application/json',
              'x-subscription-token': apiKey,
              'user-agent': USER_AGENT,
            },
          },
          timeoutSecs,
        )
        const value = this.parseJsonBody(body)
        if (typeof value !== 'object' || value === null) {
          throw failure('error', '搜索服务响应格式不符合预期：缺少 web 对象').markHttp()
        }
        const web = (value as Record<string, unknown>).web
        if (typeof web !== 'object' || web === null) {
          throw failure('error', '搜索服务响应格式不符合预期：缺少 web 对象').markHttp()
        }
        const items = this.resultsArray(web, 'results', 'web.results')
        const raw: RawSearchResult[] = []
        for (const item of items) {
          if (typeof item !== 'object' || item === null) continue
          const record = item as Record<string, unknown>
          const url = strField(record, 'url')
          if (!url) continue
          raw.push({
            title: strField(record, 'title') ?? '',
            url,
            summary: strField(record, 'description') ?? '',
          })
        }
        return raw
      }
      case 'deepseek': {
        const endpoint = providerEndpoint(base, provider)
        const apiKey = resolveSearchKey(this.config)
        if (!apiKey) throw failure('error', '搜索服务未配置：deepseek 缺少 API key')
        const payload: Record<string, unknown> = {
          query,
          count: Math.min(50, Math.max(1, this.config.count)),
          need_content: this.config.need_content,
        }
        const ori = nonEmpty(this.config.ori_question) ?? fallbackOriQuestion
        if (ori) {
          const sanitized = sanitizeText(policy, ori).trim()
          if (sanitized) payload.ori_question = sanitized
        }
        const localization = nonEmpty(this.config.localization)
        if (localization) {
          const sanitized = sanitizeText(policy, localization).trim()
          if (sanitized) payload.localization = sanitized
        }
        const body = await this.executeRequest(
          provider,
          endpoint,
          {
            method: 'POST',
            headers: {
              accept: 'application/json',
              'content-type': 'application/json',
              authorization: `Bearer ${apiKey}`,
              'user-agent': USER_AGENT,
            },
            body: JSON.stringify(payload),
          },
          timeoutSecs,
        )
        const value = this.parseJsonBody(body)
        const items = this.resultsArray(value, 'results', 'results')
        const raw: RawSearchResult[] = []
        for (const item of items) {
          if (typeof item !== 'object' || item === null) continue
          const record = item as Record<string, unknown>
          const url = strField(record, 'url')
          if (!url) continue
          const summary = firstStrField(record, ['summary', 'snippet', 'content']) ?? ''
          const siteNameRaw = strField(record, 'site_name')
          const dateRaw = strField(record, 'date')
          const scoreRaw = record.rerank_score ?? record.authority
          const result: RawSearchResult = {
            title: strField(record, 'title') ?? '',
            url,
            summary,
          }
          const siteName = siteNameRaw ? cleanExternalText(siteNameRaw, 120) : ''
          if (siteName) result.site_name = siteName
          const date = dateRaw ? cleanExternalText(dateRaw, 80) : ''
          if (date) result.date = date
          if (typeof scoreRaw === 'number' && Number.isFinite(scoreRaw)) result.score = scoreRaw
          raw.push(result)
          if (raw.length >= MAX_RAW_RESULTS) break
        }
        return raw
      }
      case 'duckduckgo': {
        const endpoint = new URL(providerEndpoint(base, provider))
        endpoint.searchParams.set('q', query)
        const body = await this.executeRequest(
          provider,
          endpoint.toString(),
          {
            method: 'GET',
            headers: { accept: 'text/html,application/xhtml+xml', 'user-agent': USER_AGENT },
          },
          timeoutSecs,
        )
        return parseDuckDuckGoHtml(body.toString('utf8'))
      }
    }
  }

  async search(req: SearchRequest): Promise<SearchOutcome> {
    const started = performance.now()
    const config = { ...this.config }
    const provider = searchModeLabel(config)
    const policy = req.share ?? defaultSharePolicy()
    if (!searchIsConfigured(config)) {
      return {
        status: 'unconfigured',
        results: [],
        provider,
        error: `搜索服务未配置：${unconfiguredSearchReason(config)}`,
        duration_ms: elapsedMs(started),
        external_calls: 0,
      }
    }
    const providerKind = config.provider as SearchProvider
    let query: string
    try {
      query = prepareSearchQuery(policy, req.query)
    } catch (error) {
      return {
        status: 'error',
        results: [],
        provider,
        error: (error as Error).message,
        duration_ms: elapsedMs(started),
        external_calls: 0,
      }
    }
    // Deterministic query cleanup runs AFTER sanitization so flag-shaped
    // tokens/secrets are already redacted before event-name patterns see them.
    // A rewritten query keeps the original sanitized text as DeepSeek's
    // `ori_question` so provider-side intent/rerank still sees the full query.
    let plan: SearchQueryPlan = { original: query, query, changed: false, notes: [] }
    if (config.rewrite_query) {
      plan = rewriteSearchQuery(query, { eventTerms: config.event_terms })
    }
    const effectiveQuery = plan.query
    const fallbackOriQuestion = plan.changed ? plan.original : undefined
    const timeoutSecs = Math.max(1, config.timeout_secs)
    let raw: RawSearchResult[]
    try {
      raw = await this.execute(providerKind, effectiveQuery, policy, timeoutSecs, fallbackOriQuestion)
    } catch (error) {
      if (error instanceof SearchFailure) {
        if (error.status !== 'timeout' && error.message.includes('超时')) {
          return {
            status: 'timeout',
            results: [],
            provider,
            error: `搜索服务请求超时（超过 ${timeoutSecs} 秒）`,
            duration_ms: elapsedMs(started),
            external_calls: error.httpAttempted ? 1 : 0,
          }
        }
        if (error.status === 'timeout') {
          return {
            status: 'timeout',
            results: [],
            provider,
            error: `搜索服务请求超时（超过 ${timeoutSecs} 秒）`,
            duration_ms: elapsedMs(started),
            external_calls: error.httpAttempted ? 1 : 0,
          }
        }
        return error.intoOutcome(provider, started)
      }
      return {
        status: 'error',
        results: [],
        provider,
        error: error instanceof Error ? error.message : String(error),
        duration_ms: elapsedMs(started),
        external_calls: 1,
      }
    }
    const results = mergeSearchResults(raw, config.max_results)
    const durationMs = elapsedMs(started)
    let usage: ModelUsage | undefined
    if (providerKind === 'deepseek') {
      usage = {
        provider: 'deepseek',
        model: 'deepseek-search',
        cost_usd: DEEPSEEK_COST_PER_CALL_USD,
        calls: 1,
        latency_ms: durationMs,
      }
    }
    const outcome: SearchOutcome = {
      status: results.length ? 'ok' : 'no_match',
      results,
      provider,
      query: effectiveQuery,
      query_changed: plan.changed,
      query_notes: plan.notes,
      duration_ms: durationMs,
      external_calls: 1,
    }
    if (usage) outcome.usage = usage
    return outcome
  }
}
