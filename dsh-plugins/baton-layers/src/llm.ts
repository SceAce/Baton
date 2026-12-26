import type {
  AppConfig,
  DialogueConfig,
  FingerprintConfig,
  ModelConfig,
  ModelUsage,
  PoolConfig,
  ProviderConfig,
  RoleConfig,
} from './types.ts'
import { nonEmpty } from './util.ts'

export type Role =
  | 'workflow_main'
  | 'exploration'
  | 'dialogue_organizer'
  | 'dialogue_reasoning'
  | 'embedding'

export interface ChatOptions {
  system: string
  user: string
  temperature?: number
  max_tokens?: number
  endpoint_style?: 'openai_compatible' | 'legacy_dialogue'
  user_agent?: string
}

export interface ChatResult {
  content: string
  usage: ModelUsage
  provider: string
  model: string
  pool?: string
  role?: Role
}

export interface EmbeddingsResult {
  vectors: number[][]
  usage: ModelUsage
  provider: string
  model: string
  pool?: string
  role?: Role
}

export type RouterErrorKind =
  | 'unconfigured'
  | 'invalid_url'
  | 'timeout'
  | 'connect'
  | 'transport'
  | 'http'
  | 'invalid_response'

export class RouterError extends Error {
  readonly kind: RouterErrorKind
  readonly status?: number
  readonly timeoutSecs?: number
  readonly issue?: string
  readonly usage?: ModelUsage
  readonly attempts: Array<Record<string, unknown>>

  constructor(
    kind: RouterErrorKind,
    message: string,
    options: {
      status?: number
      timeoutSecs?: number
      issue?: string
      usage?: ModelUsage
      attempts?: Array<Record<string, unknown>>
    } = {},
  ) {
    super(message)
    this.name = 'RouterError'
    this.kind = kind
    this.status = options.status
    this.timeoutSecs = options.timeoutSecs
    this.issue = options.issue
    this.usage = options.usage
    this.attempts = options.attempts ?? []
  }
}

export interface ResolvedMember {
  providerName: string
  provider: ProviderConfig
  modelName: string
  model: ModelConfig
  pool?: string
}

export interface ResolvedTarget {
  target: string
  pool?: string
  members: ResolvedMember[]
}

export function resolveApiKey(direct?: string, envName?: string): string | undefined {
  const value = nonEmpty(direct)
  if (value) return value
  const name = nonEmpty(envName)
  if (!name) return undefined
  const envValue = process.env[name]?.trim()
  return envValue ? envValue : undefined
}

/**
 * Normalize a legacy `[dialogue].base_url` into an OpenAI-compatible API root.
 *
 * Many OpenAI-compatible gateways (e.g. `https://host`) serve chat completions
 * under `/v1/chat/completions`; legacy dialogue requests used to be sent to
 * `/chat/completions` and failed with 403/timeouts. We therefore only append
 * `/v1` when the base URL has no path or just `/`. A base URL that already has
 * `/v1` or any other non-root path is left untouched, so custom provider
 * prefixes (e.g. `https://host/api`) keep working. Only dialogue config should
 * call this; provider `base_url` values are handled by `normalizeChatUrl` and
 * stay untouched.
 */
export function normalizeDialogueBaseUrl(baseUrl: string): string {
  const trimmed = baseUrl.trim()
  if (!trimmed) throw new RouterError('invalid_url', 'base_url 为空')
  let url: URL
  try {
    url = new URL(trimmed)
  } catch {
    throw new RouterError('invalid_url', 'base_url 配置无效（需要 http/https URL）')
  }
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname) {
    throw new RouterError('invalid_url', 'base_url 配置无效（需要 http/https URL）')
  }
  url.search = ''
  url.hash = ''
  const path = url.pathname.replace(/\/+$/, '')
  if (path === '') {
    url.pathname = '/v1'
    return url.toString()
  }
  url.pathname = path
  return url.toString()
}

export function normalizeChatUrl(baseUrl: string, style: 'openai_compatible' | 'legacy_dialogue' = 'openai_compatible'): string {
  const trimmed = baseUrl.trim()
  if (!trimmed) throw new RouterError('invalid_url', 'base_url 为空')
  let url: URL
  try {
    url = new URL(trimmed)
  } catch {
    throw new RouterError('invalid_url', 'base_url 配置无效（需要 http/https URL）')
  }
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname) {
    throw new RouterError('invalid_url', 'base_url 配置无效（需要 http/https URL）')
  }
  url.search = ''
  url.hash = ''
  const path = url.pathname.replace(/\/+$/, '')
  let endpointPath: string
  if (style === 'legacy_dialogue') {
    // Dialogue roots without a path historically hit `/chat/completions`; most
    // gateways only expose `/v1/chat/completions`. Keep `/v1` and custom
    // non-root prefixes (e.g. `/api`) as configured.
    if (path.endsWith('/chat/completions')) endpointPath = path
    else if (path === '' || path === '/v1') endpointPath = '/v1/chat/completions'
    else endpointPath = `${path}/chat/completions`
  } else if (path.endsWith('/chat/completions')) {
    endpointPath = path
  } else if (path.endsWith('/v1')) {
    endpointPath = `${path}/chat/completions`
  } else if (path === '') {
    endpointPath = '/v1/chat/completions'
  } else {
    endpointPath = `${path}/v1/chat/completions`
  }
  url.pathname = endpointPath
  return url.toString()
}

export function normalizeEmbeddingsUrl(baseUrl: string): string {
  const trimmed = baseUrl.trim()
  if (!trimmed) throw new RouterError('invalid_url', '嵌入服务 base_url 为空')
  let url: URL
  try {
    url = new URL(trimmed)
  } catch {
    throw new RouterError('invalid_url', '嵌入服务 base_url 不是合法的 URL')
  }
  if (!['http:', 'https:'].includes(url.protocol) || !url.hostname) {
    throw new RouterError('invalid_url', '嵌入服务 base_url 仅支持 http:// 或 https://')
  }
  const path = url.pathname.replace(/\/+$/, '')
  url.pathname = path.endsWith('/embeddings')
    ? path
    : path === ''
      ? '/v1/embeddings'
      : `${path}/embeddings`
  url.hash = ''
  return url.toString()
}

export function computeCost(
  promptTokens: number,
  completionTokens: number,
  inputCostPer1k: number,
  outputCostPer1k: number,
): number {
  return (promptTokens / 1000) * inputCostPer1k + (completionTokens / 1000) * outputCostPer1k
}

function extractChatContent(root: unknown): { ok: true; text: string } | { ok: false; issue: string } {
  if (typeof root !== 'object' || root === null) return { ok: false, issue: '响应不是对象' }
  const record = root as Record<string, unknown>
  const choices = record.choices
  if (!Array.isArray(choices) || choices.length === 0) {
    return { ok: false, issue: '响应缺少 choices[0].message.content' }
  }
  const first = choices[0]
  if (typeof first !== 'object' || first === null) return { ok: false, issue: 'choices[0] 不是对象' }
  const message = (first as Record<string, unknown>).message
  if (typeof message !== 'object' || message === null) return { ok: false, issue: '缺少 message' }
  const content = (message as Record<string, unknown>).content
  if (typeof content === 'string') return { ok: true, text: content }
  if (Array.isArray(content)) {
    let out = ''
    for (const part of content) {
      if (typeof part === 'string') {
        out += part
      } else if (typeof part === 'object' && part !== null) {
        const text = (part as Record<string, unknown>).text
        if (typeof text === 'string') out += text
      }
    }
    return { ok: true, text: out }
  }
  return { ok: false, issue: 'choices[0].message.content 类型不支持' }
}

function parseUsage(root: unknown): { prompt?: number; completion?: number } {
  if (typeof root !== 'object' || root === null) return {}
  const usage = (root as Record<string, unknown>).usage
  if (typeof usage !== 'object' || usage === null) return {}
  const record = usage as Record<string, unknown>
  const asToken = (value: unknown): number | undefined =>
    typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : undefined
  return {
    prompt: asToken(record.prompt_tokens) ?? asToken(record.total_tokens),
    completion: asToken(record.completion_tokens),
  }
}

async function readBoundedBody(response: Response, maxBytes = 4 * 1024 * 1024): Promise<Buffer> {
  const contentLength = response.headers.get('content-length')
  if (contentLength && Number(contentLength) > maxBytes) {
    throw new RouterError('invalid_response', '模型服务响应体过大', { issue: 'too_large' })
  }
  const arrayBuffer = await response.arrayBuffer()
  if (arrayBuffer.byteLength > maxBytes) {
    throw new RouterError('invalid_response', '模型服务响应体过大', { issue: 'too_large' })
  }
  return Buffer.from(arrayBuffer)
}

function isAbortError(error: unknown): boolean {
  return (
    error instanceof Error &&
    (error.name === 'AbortError' || error.name === 'TimeoutError' || error.name === 'Timeout')
  )
}

function networkErrorKind(error: unknown): 'timeout' | 'connect' | 'transport' {
  if (isAbortError(error)) return 'timeout'
  const cause = (error as { cause?: { code?: string } } | null)?.cause
  const code = cause?.code ?? (error as { code?: string } | null)?.code ?? ''
  if (code === 'ECONNREFUSED') return 'connect'
  return 'transport'
}

function mapFetchError(error: unknown, timeoutSecs: number): RouterError {
  const kind = networkErrorKind(error)
  if (kind === 'timeout') {
    return new RouterError('timeout', `模型请求超时（超过 ${timeoutSecs} 秒）`, { timeoutSecs })
  }
  return new RouterError(kind, kind === 'connect' ? '无法连接到模型服务' : '模型服务请求失败')
}

export class ModelRouter {
  readonly providers: Record<string, ProviderConfig>
  readonly models: Record<string, ModelConfig>
  readonly pools: Record<string, PoolConfig>
  readonly roles: RoleConfig

  constructor(config: Pick<AppConfig, 'providers' | 'models' | 'pools' | 'roles'>) {
    this.providers = config.providers
    this.models = config.models
    this.pools = config.pools
    this.roles = config.roles
  }

  resolveRole(role: Role): ResolvedTarget {
    const target = this.roles[role]
    if (!target || !target.trim()) {
      throw new RouterError('unconfigured', `角色 ${role} 未配置`)
    }
    return this.resolveTarget(target)
  }

  resolveTarget(target: string): ResolvedTarget {
    const name = target.trim()
    if (!name) throw new RouterError('unconfigured', '模型/模型池名称为空')
    const pool = this.pools[name]
    if (pool) {
      if (pool.members.length === 0) {
        throw new RouterError('unconfigured', `模型池 ${name} 没有成员`)
      }
      const members = pool.members.map(member => this.resolveModel(member, name))
      return { target: name, pool: name, members }
    }
    return { target: name, members: [this.resolveModel(name, undefined)] }
  }

  private resolveModel(rawName: string, pool?: string): ResolvedMember {
    const name = rawName.trim()
    const model = this.models[name]
    if (!model) throw new RouterError('unconfigured', `未找到模型：${name}`)
    const provider = this.providers[model.provider]
    if (!provider) {
      throw new RouterError('unconfigured', `模型 ${name} 引用的 provider 不存在：${model.provider}`)
    }
    if (!provider.base_url.trim()) {
      throw new RouterError('invalid_url', `provider ${model.provider} 缺少 base_url`)
    }
    if (!model.model.trim()) {
      throw new RouterError('unconfigured', `模型 ${name} 缺少 model 名称`)
    }
    return {
      providerName: model.provider,
      provider,
      modelName: name,
      model,
      pool,
    }
  }

  async chat(role: Role, options: ChatOptions): Promise<ChatResult> {
    const resolved = this.resolveRole(role)
    const attempts: Array<Record<string, unknown>> = []
    let lastError: RouterError | undefined
    for (const member of resolved.members) {
      const started = performance.now()
      try {
        const result = await this.chatMember(member, options)
        const usage: ModelUsage = {
          provider: member.providerName,
          model: member.model.model,
          role,
          prompt_tokens: result.promptTokens ?? null,
          completion_tokens: result.completionTokens ?? null,
          cost_usd: computeCost(
            result.promptTokens ?? 0,
            result.completionTokens ?? 0,
            member.model.input_cost_per_1k,
            member.model.output_cost_per_1k,
          ),
          calls: 1,
        }
        attempts.push({
          provider: member.providerName,
          model: member.model.model,
          status: 'ok',
          latency_ms: Math.round(performance.now() - started),
        })
        return {
          content: result.content,
          usage,
          provider: member.providerName,
          model: member.model.model,
          pool: resolved.pool,
          role,
        }
      } catch (error) {
        const routerError =
          error instanceof RouterError
            ? error
            : new RouterError('transport', error instanceof Error ? error.message : String(error))
        attempts.push({
          provider: member.providerName,
          model: member.model.model,
          status: routerError.kind,
          http_status: routerError.status,
          message: routerError.message,
          latency_ms: Math.round(performance.now() - started),
        })
        lastError = new RouterError(routerError.kind, routerError.message, {
          status: routerError.status,
          timeoutSecs: routerError.timeoutSecs,
          issue: routerError.issue,
          usage: routerError.usage,
          attempts: [...attempts],
        })
        // Continue to the next pool member on transport/timeout/http errors.
      }
    }
    throw lastError ?? new RouterError('unconfigured', '模型池没有可用成员', { attempts })
  }

  private async chatMember(
    member: ResolvedMember,
    options: ChatOptions,
  ): Promise<{ content: string; promptTokens?: number; completionTokens?: number }> {
    const timeoutSecs = Math.max(1, member.provider.timeout_secs || member.model.timeout_secs || 60)
    const endpoint = normalizeChatUrl(
      member.provider.base_url,
      options.endpoint_style ?? 'openai_compatible',
    )
    const body: Record<string, unknown> = {
      model: member.model.model.trim(),
      messages: [
        { role: 'system', content: options.system },
        { role: 'user', content: options.user },
      ],
      temperature: options.temperature ?? member.model.temperature,
      stream: false,
    }
    const maxTokens = options.max_tokens ?? member.model.max_tokens
    if (maxTokens !== undefined) body.max_tokens = maxTokens
    if (member.model.reasoning_effort?.trim()) {
      body.reasoning_effort = member.model.reasoning_effort.trim()
    }
    const headers: Record<string, string> = {
      accept: 'application/json',
      'content-type': 'application/json',
    }
    if (options.user_agent) headers['user-agent'] = options.user_agent
    const apiKey = resolveApiKey(member.provider.api_key, member.provider.api_key_env)
    if (apiKey) headers.authorization = `Bearer ${apiKey}`

    let response: Response
    try {
      response = await fetch(endpoint, {
        method: 'POST',
        headers,
        body: JSON.stringify(body),
        redirect: 'error',
        signal: AbortSignal.timeout(timeoutSecs * 1000),
      })
    } catch (error) {
      throw mapFetchError(error, timeoutSecs)
    }
    if (!response.ok) {
      throw new RouterError('http', `模型服务返回 HTTP ${response.status}`, {
        status: response.status,
      })
    }
    let bytes: Buffer
    try {
      bytes = await readBoundedBody(response)
    } catch (error) {
      if (error instanceof RouterError) throw error
      throw mapFetchError(error, timeoutSecs)
    }
    let root: unknown
    try {
      root = JSON.parse(bytes.toString('utf8'))
    } catch {
      throw new RouterError('invalid_response', '模型服务响应不是有效的 JSON', {
        issue: 'not_json',
      })
    }
    const usage = parseUsage(root)
    const record = root as Record<string, unknown>
    const choices = record.choices
    const first = Array.isArray(choices) ? (choices[0] as Record<string, unknown> | undefined) : undefined
    if (first && typeof first.finish_reason === 'string' && first.finish_reason === 'length') {
      const maxTokensUsed = maxTokens ?? null
      throw new RouterError('invalid_response', `模型响应被 max_tokens 截断（max_tokens=${maxTokensUsed ?? '未设置'}）`, {
        issue: 'truncated',
        usage: {
          provider: member.providerName,
          model: member.model.model,
          prompt_tokens: usage.prompt ?? null,
          completion_tokens: usage.completion ?? null,
          calls: 1,
        },
      })
    }
    const extracted = extractChatContent(root)
    if (!extracted.ok) {
      throw new RouterError('invalid_response', `模型服务响应格式异常：${extracted.issue}`, {
        issue: 'bad_content',
      })
    }
    if (!extracted.text.trim()) {
      throw new RouterError('invalid_response', '模型服务返回内容为空', { issue: 'empty_content' })
    }
    return { content: extracted.text, promptTokens: usage.prompt, completionTokens: usage.completion }
  }

  async embeddings(role: Role, inputs: string[]): Promise<EmbeddingsResult> {
    const resolved = this.resolveRole(role)
    const attempts: Array<Record<string, unknown>> = []
    let lastError: RouterError | undefined
    for (const member of resolved.members) {
      const started = performance.now()
      try {
        const result = await this.embeddingsMember(member, inputs)
        const usage: ModelUsage = {
          provider: member.providerName,
          model: member.model.model,
          role,
          prompt_tokens: result.promptTokens ?? null,
          completion_tokens: result.completionTokens ?? null,
          cost_usd: computeCost(
            result.promptTokens ?? 0,
            result.completionTokens ?? 0,
            member.model.input_cost_per_1k,
            member.model.output_cost_per_1k,
          ),
          calls: 1,
        }
        attempts.push({
          provider: member.providerName,
          model: member.model.model,
          status: 'ok',
          latency_ms: Math.round(performance.now() - started),
        })
        return {
          vectors: result.vectors,
          usage,
          provider: member.providerName,
          model: member.model.model,
          pool: resolved.pool,
          role,
        }
      } catch (error) {
        const routerError =
          error instanceof RouterError
            ? error
            : new RouterError('transport', error instanceof Error ? error.message : String(error))
        attempts.push({
          provider: member.providerName,
          model: member.model.model,
          status: routerError.kind,
          http_status: routerError.status,
          message: routerError.message,
          latency_ms: Math.round(performance.now() - started),
        })
        lastError = new RouterError(routerError.kind, routerError.message, {
          status: routerError.status,
          timeoutSecs: routerError.timeoutSecs,
          issue: routerError.issue,
          usage: routerError.usage,
          attempts: [...attempts],
        })
      }
    }
    throw lastError ?? new RouterError('unconfigured', '模型池没有可用成员', { attempts })
  }

  private async embeddingsMember(
    member: ResolvedMember,
    inputs: string[],
  ): Promise<{ vectors: number[][]; promptTokens?: number; completionTokens?: number }> {
    const timeoutSecs = Math.max(1, member.provider.timeout_secs || member.model.timeout_secs || 60)
    const endpoint = normalizeEmbeddingsUrl(member.provider.base_url)
    const headers: Record<string, string> = {
      accept: 'application/json',
      'content-type': 'application/json',
    }
    const apiKey = resolveApiKey(member.provider.api_key, member.provider.api_key_env)
    if (apiKey) headers.authorization = `Bearer ${apiKey}`
    let response: Response
    try {
      response = await fetch(endpoint, {
        method: 'POST',
        headers,
        body: JSON.stringify({ model: member.model.model.trim(), input: inputs }),
        redirect: 'error',
        signal: AbortSignal.timeout(timeoutSecs * 1000),
      })
    } catch (error) {
      throw mapFetchError(error, timeoutSecs)
    }
    if (!response.ok) {
      throw new RouterError('http', `嵌入服务返回 HTTP ${response.status}`, {
        status: response.status,
      })
    }
    let bytes: Buffer
    try {
      bytes = await readBoundedBody(response)
    } catch (error) {
      if (error instanceof RouterError) throw error
      throw mapFetchError(error, timeoutSecs)
    }
    let root: unknown
    try {
      root = JSON.parse(bytes.toString('utf8'))
    } catch {
      throw new RouterError('invalid_response', '嵌入服务响应格式错误：不是合法 JSON', {
        issue: 'not_json',
      })
    }
    const vectors = parseEmbeddings(root, inputs.length)
    const usage = parseUsage(root)
    return { vectors, promptTokens: usage.prompt, completionTokens: usage.completion }
  }
}

export function parseEmbeddings(root: unknown, expected: number): number[][] {
  if (typeof root !== 'object' || root === null) {
    throw new RouterError('invalid_response', '嵌入服务响应格式错误：不是对象', {
      issue: 'bad_payload',
    })
  }
  const data = (root as Record<string, unknown>).data
  if (!Array.isArray(data)) {
    throw new RouterError('invalid_response', '嵌入服务响应格式错误：缺少 data 数组', {
      issue: 'bad_payload',
    })
  }
  if (data.length !== expected) {
    throw new RouterError(
      'invalid_response',
      `嵌入服务返回的向量数量不匹配（期望 ${expected}，实际 ${data.length}）`,
      { issue: 'bad_payload' },
    )
  }
  const indexedCount = data.filter(
    item => typeof item === 'object' && item !== null && 'index' in (item as Record<string, unknown>),
  ).length
  const useIndex = indexedCount === data.length
  if (indexedCount !== 0 && !useIndex) {
    throw new RouterError('invalid_response', '嵌入服务响应格式错误：data 中 index 字段不完整', {
      issue: 'bad_payload',
    })
  }
  const slots: Array<number[] | undefined> = new Array(expected).fill(undefined)
  data.forEach((item, position) => {
    if (typeof item !== 'object' || item === null) {
      throw new RouterError('invalid_response', '嵌入服务响应格式错误：data 元素不是对象', {
        issue: 'bad_payload',
      })
    }
    const record = item as Record<string, unknown>
    const embedding = record.embedding
    if (!Array.isArray(embedding)) {
      throw new RouterError(
        'invalid_response',
        `嵌入服务响应格式错误：data[${position}] 缺少 embedding 向量`,
        { issue: 'bad_payload' },
      )
    }
    if (embedding.length === 0) {
      throw new RouterError(
        'invalid_response',
        `嵌入服务响应格式错误：data[${position}] 的 embedding 为空`,
        { issue: 'bad_payload' },
      )
    }
    const vector: number[] = []
    for (const value of embedding) {
      if (typeof value !== 'number' || !Number.isFinite(value)) {
        throw new RouterError(
          'invalid_response',
          `嵌入服务响应格式错误：data[${position}] 的 embedding 包含非数值`,
          { issue: 'bad_payload' },
        )
      }
      const f32 = Math.fround(value)
      if (!Number.isFinite(f32)) {
        throw new RouterError(
          'invalid_response',
          `嵌入服务响应格式错误：data[${position}] 的 embedding 包含非有限数值`,
          { issue: 'bad_payload' },
        )
      }
      vector.push(f32)
    }
    const slot = useIndex ? (record.index as number) : position
    if (!Number.isInteger(slot) || slot < 0 || slot >= expected) {
      throw new RouterError('invalid_response', `嵌入服务响应格式错误：index ${String(slot)} 越界`, {
        issue: 'bad_payload',
      })
    }
    if (slots[slot] !== undefined) {
      throw new RouterError('invalid_response', `嵌入服务响应格式错误：index ${slot} 重复`, {
        issue: 'bad_payload',
      })
    }
    slots[slot] = vector
  })
  const vectors: number[][] = []
  for (let i = 0; i < expected; i += 1) {
    const slot = slots[i]
    if (!slot) {
      throw new RouterError('invalid_response', `嵌入服务响应格式错误：index ${i} 缺失`, {
        issue: 'bad_payload',
      })
    }
    vectors.push(slot)
  }
  const dimension = vectors[0]?.length ?? 0
  vectors.forEach((vector, index) => {
    if (vector.length !== dimension) {
      throw new RouterError(
        'invalid_response',
        `嵌入服务返回的向量维度不一致（第 0 个为 ${dimension} 维，第 ${index} 个为 ${vector.length} 维）`,
        { issue: 'bad_payload' },
      )
    }
  })
  return vectors
}

/** Build a two-role router from the legacy dialogue config (base_url + small/reasoning models). */
export function routerFromDialogueConfig(config: DialogueConfig): ModelRouter {
  const providers: Record<string, ProviderConfig> = {}
  const models: Record<string, ModelConfig> = {}
  const roles: RoleConfig = {}
  const baseUrl = nonEmpty(config.base_url)
  const timeout = Math.max(1, config.timeout_secs)
  if (baseUrl) {
    // Only legacy dialogue base URLs get the root `/v1` normalization; fall
    // back to the raw value so invalid URLs still surface as RouterError at
    // request time (as before) instead of throwing during service setup.
    let normalizedBaseUrl = baseUrl
    try {
      normalizedBaseUrl = normalizeDialogueBaseUrl(baseUrl)
    } catch {
      normalizedBaseUrl = baseUrl
    }
    providers['openai-compatible'] = {
      kind: 'openai_compatible',
      base_url: normalizedBaseUrl,
      api_key: nonEmpty(config.api_key),
      api_key_env: nonEmpty(config.api_key_env),
      timeout_secs: timeout,
    }
  }
  if (nonEmpty(config.small_model)) {
    models['dialogue-organizer'] = {
      provider: 'openai-compatible',
      model: config.small_model!.trim(),
      temperature: 0.2,
      input_cost_per_1k: 0,
      output_cost_per_1k: 0,
      timeout_secs: timeout,
    }
    roles.dialogue_organizer = 'dialogue-organizer'
  }
  if (nonEmpty(config.reasoning_model)) {
    models['dialogue-reasoning'] = {
      provider: 'openai-compatible',
      model: config.reasoning_model!.trim(),
      temperature: 0.3,
      input_cost_per_1k: 0,
      output_cost_per_1k: 0,
      timeout_secs: timeout,
    }
    roles.dialogue_reasoning = 'dialogue-reasoning'
  }
  return new ModelRouter({ providers, models, pools: {}, roles })
}

/** Build an embedding-only router from fingerprint config (used by local_model). */
export function routerFromFingerprintConfig(config: FingerprintConfig): ModelRouter {
  const providers: Record<string, ProviderConfig> = {}
  const models: Record<string, ModelConfig> = {}
  const roles: RoleConfig = {}
  const baseUrl = nonEmpty(config.base_url)
  const modelName = nonEmpty(config.model)
  const timeout = Math.max(1, config.timeout_secs)
  if (baseUrl) {
    providers['embedding-provider'] = {
      kind: 'openai_compatible',
      base_url: baseUrl,
      api_key: nonEmpty(config.api_key),
      api_key_env: nonEmpty(config.api_key_env),
      timeout_secs: timeout,
    }
  }
  if (modelName) {
    models['embedding-model'] = {
      provider: 'embedding-provider',
      model: modelName,
      temperature: 0,
      input_cost_per_1k: 0,
      output_cost_per_1k: 0,
      timeout_secs: timeout,
    }
    roles.embedding = 'embedding-model'
  }
  return new ModelRouter({ providers, models, pools: {}, roles })
}
