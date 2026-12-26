import type {
  FingerprintCandidate,
  FingerprintConfig,
  FingerprintInput,
  FingerprintResult,
  ModuleStatus,
  ModelUsage,
  SharePolicy,
} from '../types.ts'
import {
  computeCost,
  normalizeEmbeddingsUrl,
  parseEmbeddings,
  resolveApiKey,
  RouterError,
} from '../llm.ts'
import { sanitizeText } from '../privacy.ts'
import { charCount } from '../util.ts'
import { poolLimit } from './fusion.ts'
import type { KbEntry } from './local.ts'
import { attachCardDetails, describeKind } from './local.ts'

export const MAX_LOCAL_TEXT_CHARS = 8000

function truncateCharsSuffix(text: string, maxChars: number): string {
  const chars = Array.from(text)
  if (chars.length <= maxChars) return text
  return `${chars.slice(0, Math.max(0, maxChars - 1)).join('')}…`
}

function filenameTokens(filename: string): string[] {
  const tokens: string[] = []
  for (const piece of filename.split(/[^\p{L}\p{N}]+/u)) {
    const lowered = piece.toLowerCase()
    if (charCount(lowered) >= 2 && !tokens.includes(lowered)) tokens.push(lowered)
  }
  return tokens
}

function unknownOr(value: unknown): string {
  if (value === undefined || value === null) return 'unknown'
  return String(value)
}

/** Probe keys the structured encoder already interprets; anything else is extra. */
const KNOWN_PROBE_KEYS = new Set([
  'filename', 'extension', 'mime', 'kind', 'elf', 'archive', 'pdf', 'image', 'text',
  'encoding', 'utf8', 'printable_ratio', 'unknown_fields', 'notes',
])

/**
 * Collect untyped string/list observations the caller put on `probe` under
 * its own key names (`binary_strings`, `strings`, `contents`, `extra`, ...).
 * Models naturally attach evidence this way; dropping it wasted the structured
 * context they had already extracted.
 */
function extraProbeStrings(probe: Record<string, unknown>): string[] {
  const out: string[] = []
  for (const [key, value] of Object.entries(probe)) {
    if (KNOWN_PROBE_KEYS.has(key)) continue
    if (typeof value === 'string' && value.trim()) out.push(value.trim())
    else if (Array.isArray(value)) {
      for (const item of value) {
        if (typeof item === 'string' && item.trim()) out.push(item.trim())
      }
    }
  }
  return out
}

/** Build the outbound embedding query text for one material (port of embedding.rs). */
export function buildQueryText(input: FingerprintInput, policy: SharePolicy): string {
  const probe = (input.probe ?? {}) as Record<string, unknown> & FingerprintInput['probe'] & object
  const parts: string[] = []
  parts.push(`filename: ${input.filename}`)
  const tokens = filenameTokens(input.filename)
  if (tokens.length) parts.push(`filename_tokens: ${tokens.join(' ')}`)
  const kind = (input.kind ?? 'text').toLowerCase()
  parts.push(`kind: ${kind}`)
  if (probe.extension) parts.push(`extension: ${probe.extension}`)
  const mime = (probe.mime ?? '').trim()
  if (mime) parts.push(`mime: ${mime}`)
  if (probe.elf) {
    parts.push(
      `elf: class=${probe.elf.class ?? ''} endianness=${probe.elf.endianness ?? ''} type=${probe.elf.elf_type ?? ''} machine=${probe.elf.machine ?? ''} entry=0x${Number(probe.elf.entry ?? 0).toString(16)} stripped=${unknownOr(probe.elf.stripped)}`,
    )
  }
  if (probe.archive) {
    let line = `archive: format=${probe.archive.format ?? ''} entry_count=${probe.archive.entry_count ?? 0} truncated=${probe.archive.truncated ?? false} encrypted=${unknownOr(probe.archive.encrypted)}`
    if (probe.archive.entries?.length) {
      const names = probe.archive.entries
        .slice(0, 50)
        .map(entry => entry.name ?? '')
        .join(', ')
      const joined = truncateCharsSuffix(names, 2000)
      line += ` entries=[${joined}]`
    }
    parts.push(line)
  }
  if (probe.pdf) {
    parts.push(
      `pdf: header=${probe.pdf.header ?? ''} encrypted=${unknownOr(probe.pdf.encrypted)} page_count=${unknownOr(probe.pdf.page_count)}`,
    )
  }
  if (probe.image) {
    parts.push(
      `image: format=${probe.image.format ?? ''} width=${unknownOr(probe.image.width)} height=${unknownOr(probe.image.height)}`,
    )
  }
  if (probe.text) {
    parts.push(
      `text: encoding=${probe.encoding ?? 'unknown'} lines=${probe.text.line_count ?? 0} chars=${probe.text.char_count ?? 0} words=${probe.text.word_count ?? 0} utf8=${probe.utf8 ?? false} printable_ratio=${(probe.printable_ratio ?? 0).toFixed(3)}`,
    )
  }
  if (probe.unknown_fields?.length) {
    parts.push(`unknown_fields: ${probe.unknown_fields.join(', ')}`)
  }
  if (probe.notes?.length) {
    parts.push(`notes: ${truncateCharsSuffix(probe.notes.join('; '), 1000)}`)
  }
  const extras = extraProbeStrings(probe)
  if (extras.length) {
    parts.push(`observed: ${truncateCharsSuffix(extras.join('; '), 2000)}`)
  }
  // A free-form clue given alongside structured probes is additive, not a
  // replacement: the model may describe mid-solve findings in `text` while
  // still supplying filename/kind/probe.
  const clue = typeof input.text === 'string' ? input.text.trim() : ''
  if (clue) {
    parts.push(`clue: ${truncateCharsSuffix(clue, MAX_LOCAL_TEXT_CHARS)}`)
  }
  if (input.share_allowed && input.local_text) {
    const sanitized = sanitizeText(policy, input.local_text)
    const truncated = truncateCharsSuffix(sanitized, MAX_LOCAL_TEXT_CHARS)
    if (truncated.trim()) parts.push(`content:\n${truncated}`)
  }
  return sanitizeText(policy, parts.join('\n'))
}

export function kbEmbeddingText(entry: KbEntry, policy: SharePolicy): string {
  const parts: string[] = [entry.title]
  if (entry.summary) parts.push(entry.summary)
  if (entry.keywords.length) parts.push(`关键词: ${entry.keywords.join('、')}`)
  if (entry.excerpt && entry.excerpt !== entry.summary) parts.push(entry.excerpt)
  return sanitizeText(policy, parts.join('\n'))
}

export function sanitizeQueryText(policy: SharePolicy, text: string): string {
  const sanitized = sanitizeText(policy, text)
  if (charCount(sanitized) <= MAX_LOCAL_TEXT_CHARS) return sanitized
  return `${Array.from(sanitized).slice(0, MAX_LOCAL_TEXT_CHARS - 1).join('')}…`
}

export function cosineSimilarity(left: number[], right: number[]): number {
  let dot = 0
  let normLeft = 0
  let normRight = 0
  const length = Math.min(left.length, right.length)
  for (let i = 0; i < length; i += 1) {
    const a = left[i] as number
    const b = right[i] as number
    dot += a * b
    normLeft += a * a
    normRight += b * b
  }
  if (normLeft === 0 || normRight === 0) return 0
  return Math.min(1, Math.max(-1, dot / (Math.sqrt(normLeft) * Math.sqrt(normRight))))
}

function sortAndTruncate(candidates: FingerprintCandidate[], maxCandidates: number): FingerprintCandidate[] {
  candidates.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  return candidates.slice(0, maxCandidates)
}

function failure(status: ModuleStatus, backend: string, error: string): FingerprintResult {
  return { status, candidates: [], backend, error, duration_ms: 0, external_calls: 0 }
}

function withExternal(result: FingerprintResult): FingerprintResult {
  return { ...result, external_calls: 1 }
}

function usageFromResponse(
  root: unknown,
  model: string,
  inputCostPer1k: number,
  outputCostPer1k: number,
): ModelUsage | undefined {
  if (typeof root !== 'object' || root === null) return undefined
  const usage = (root as Record<string, unknown>).usage
  if (typeof usage !== 'object' || usage === null) return undefined
  const record = usage as Record<string, unknown>
  const asToken = (value: unknown): number | undefined =>
    typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : undefined
  const prompt = asToken(record.prompt_tokens) ?? asToken(record.total_tokens)
  const completion = asToken(record.completion_tokens)
  if (prompt === undefined && completion === undefined) return undefined
  return {
    provider: 'embedding',
    model,
    role: 'embedding',
    prompt_tokens: prompt ?? null,
    completion_tokens: completion ?? null,
    cost_usd: computeCost(prompt ?? 0, completion ?? 0, inputCostPer1k, outputCostPer1k),
    calls: 1,
  }
}

function mapRouterError(error: RouterError, backend: string): FingerprintResult {
  let status: ModuleStatus
  let message: string
  switch (error.kind) {
    case 'unconfigured':
      status = 'unconfigured'
      message = `指纹嵌入服务未配置：${error.message}`
      break
    case 'invalid_url':
      status = 'error'
      message = `嵌入服务配置无效：${error.message}`
      break
    case 'timeout':
      status = 'timeout'
      message = `嵌入服务请求超时（${error.timeoutSecs ?? '?'} 秒）`
      break
    case 'connect':
      status = 'error'
      message = '无法连接嵌入服务（网络错误）'
      break
    case 'http':
      status = 'error'
      message = `嵌入服务返回错误状态 HTTP ${error.status ?? '?'}`
      break
    case 'invalid_response':
      status = 'error'
      message = error.message
      break
    default:
      status = 'error'
      message = '嵌入服务请求失败（网络错误）'
  }
  const result = failure(status, backend, message)
  result.usage = error.usage
  const httpAttempted = !['unconfigured', 'invalid_url'].includes(error.kind)
  result.external_calls = httpAttempted ? 1 : 0
  return result
}

async function matchEmbeddingQuery(
  config: FingerprintConfig,
  entries: KbEntry[],
  queryText: string,
  materialVersionId: string | undefined,
  policy: SharePolicy,
  inputCostPer1k: number,
  outputCostPer1k: number,
): Promise<FingerprintResult> {
  const model = (config.model ?? '').trim()
  const backend = model ? `embedding:${model}` : 'embedding:unconfigured'
  const baseUrl = (config.base_url ?? '').trim()
  if (!baseUrl || !model) {
    return failure(
      'unconfigured',
      backend,
      '指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model',
    )
  }
  if (!queryText.trim()) {
    return { status: 'no_match', candidates: [], backend, duration_ms: 0, external_calls: 0 }
  }
  let endpoint: string
  try {
    endpoint = normalizeEmbeddingsUrl(baseUrl)
  } catch (error) {
    return failure('error', backend, `嵌入服务配置无效：${(error as Error).message}`)
  }
  const inputs = [queryText, ...entries.map(entry => kbEmbeddingText(entry, policy))]
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  const apiKey = resolveApiKey(config.api_key, config.api_key_env)
  if (apiKey) headers.authorization = `Bearer ${apiKey}`
  const timeoutSecs = Math.max(1, config.timeout_secs)
  let response: Response
  try {
    response = await fetch(endpoint, {
      method: 'POST',
      headers,
      body: JSON.stringify({ model, input: inputs }),
      redirect: 'error',
      signal: AbortSignal.timeout(timeoutSecs * 1000),
    })
  } catch (error) {
    if (error instanceof Error && (error.name === 'AbortError' || error.name === 'TimeoutError')) {
      return withExternal(failure('timeout', backend, `嵌入服务请求超时（${timeoutSecs} 秒）`))
    }
    const code = (error as { cause?: { code?: string } }).cause?.code
    const message = code === 'ECONNREFUSED' ? '无法连接嵌入服务（网络错误）' : '嵌入服务请求失败（网络错误）'
    return withExternal(failure('error', backend, message))
  }
  if (!response.ok) {
    return withExternal(
      failure('error', backend, `嵌入服务返回错误状态 HTTP ${response.status}`),
    )
  }
  let bytes: Buffer
  try {
    bytes = Buffer.from(await response.arrayBuffer())
    if (bytes.byteLength > 4 * 1024 * 1024) {
      return withExternal(failure('error', backend, '嵌入服务响应体过大'))
    }
  } catch (error) {
    if (error instanceof Error && (error.name === 'AbortError' || error.name === 'TimeoutError')) {
      return withExternal(failure('timeout', backend, `嵌入服务请求超时（${timeoutSecs} 秒）`))
    }
    return withExternal(failure('error', backend, '嵌入服务请求失败（网络错误）'))
  }
  let root: unknown
  try {
    root = JSON.parse(bytes.toString('utf8'))
  } catch {
    return withExternal(failure('error', backend, '嵌入服务响应格式错误：不是合法 JSON'))
  }
  const usage = usageFromResponse(root, model, inputCostPer1k, outputCostPer1k)
  let vectors: number[][]
  try {
    vectors = parseEmbeddings(root, inputs.length)
  } catch (error) {
    const result = failure('error', backend, (error as Error).message)
    result.usage = usage
    return withExternal(result)
  }
  const queryVector = vectors[0] as number[]
  const candidates: FingerprintCandidate[] = []
  entries.forEach((entry, offset) => {
    const score = cosineSimilarity(queryVector, vectors[offset + 1] as number[])
    if (score + 1e-12 < config.min_score) return
    const candidate: FingerprintCandidate = attachCardDetails({
      kb_id: entry.id,
      title: entry.title,
      score,
      source: entry.source,
      excerpt: entry.excerpt,
      matched_fields: ['embedding'],
    }, entry)
    if (materialVersionId !== undefined) candidate.material_version_id = materialVersionId
    if (entry.identity) candidate.kb_ref = entry.identity
    candidates.push(candidate)
  })
  const finalCandidates = sortAndTruncate(candidates, poolLimit(config))
  return {
    status: finalCandidates.length ? 'ok' : 'no_match',
    candidates: finalCandidates,
    backend,
    duration_ms: 0,
    usage,
    external_calls: 1,
  }
}

export async function matchEmbedding(
  config: FingerprintConfig,
  entries: KbEntry[],
  input: FingerprintInput,
  policy: SharePolicy,
  inputCostPer1k = 0,
  outputCostPer1k = 0,
): Promise<FingerprintResult> {
  return matchEmbeddingQuery(
    config,
    entries,
    buildQueryText(input, policy),
    input.material_id,
    policy,
    inputCostPer1k,
    outputCostPer1k,
  )
}

export async function matchEmbeddingText(
  config: FingerprintConfig,
  entries: KbEntry[],
  text: string,
  policy: SharePolicy,
  inputCostPer1k = 0,
  outputCostPer1k = 0,
): Promise<FingerprintResult> {
  return matchEmbeddingQuery(
    config,
    entries,
    sanitizeQueryText(policy, text),
    undefined,
    policy,
    inputCostPer1k,
    outputCostPer1k,
  )
}

export { describeKind }
