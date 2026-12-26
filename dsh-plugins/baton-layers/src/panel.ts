import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, statSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import type { IncomingMessage, ServerResponse } from 'node:http'
import { parseToml, stringifyToml, type TomlObject, type TomlValue } from './toml.ts'
import { createRuntime, reloadRuntime, type PluginRuntime, type RuntimeHolder } from './runtime.ts'
import { resolveApiKey } from './llm.ts'
import { bucketNameForSession } from './observer.ts'
import { makeSharePolicy } from './privacy.ts'
import { parseSearchProvider } from './search.ts'
import { shouldAutoStart } from './service.ts'
import { BUILTIN_TOOL_NAMES, normalizeCliConfig, validateCliConfig, type CliToolConfig } from './tools.ts'
import type { AppConfig, SearchConfig } from './types.ts'
import { charCount, nonEmpty } from './util.ts'

const API_PREFIX = '/baton-layers/api'
const MAX_BODY_BYTES = 1024 * 1024

/**
 * Session creation timestamps for the observer's session queue. The Client
 * session list carries titles and update times but not `createdAt`; the Host
 * persistence catalog has it. This is a best-effort cache: a profile without
 * `sessionPersistence`, or a failed read, simply leaves timestamps empty and
 * the Client falls back to update time / short id.
 */
let sessionCreatedCache: { at: number; map: Record<string, number> } = { at: 0, map: {} }
const SESSION_CREATED_TTL_MS = 10_000

/** Read `sessionPersistence.list()` once per TTL and map raw + bucket ids to createdAt. */
async function sessionCreatedMap(webCtx: unknown): Promise<Record<string, number>> {
  const now = Date.now()
  const ctx = webCtx as {
    get?: (key: string) => unknown
    sessionPersistence?: { list?: () => Promise<Array<{ header?: { id?: unknown; createdAt?: unknown } }>> }
  } | undefined
  const persistence = ctx?.get?.('sessionPersistence') ?? ctx?.sessionPersistence
  if (!persistence || typeof persistence.list !== 'function') {
    // No persistence service on this call (unit tests, headless helpers):
    // reuse the last known map without poisoning the TTL for a later real call.
    return sessionCreatedCache.map
  }
  if (
    sessionCreatedCache.at > 0 &&
    now - sessionCreatedCache.at < SESSION_CREATED_TTL_MS &&
    Object.keys(sessionCreatedCache.map).length > 0
  ) {
    return sessionCreatedCache.map
  }
  try {
    const snapshots = await persistence.list()
    const map: Record<string, number> = {}
    for (const snapshot of snapshots) {
      const id = snapshot?.header?.id
      const createdAt = snapshot?.header?.createdAt
      if (typeof id === 'string' && id && typeof createdAt === 'number' && Number.isFinite(createdAt)) {
        map[id] = createdAt
        map[bucketNameForSession(id)] = createdAt
      }
    }
    sessionCreatedCache = { at: now, map }
    return map
  } catch {
    // Do not thrash a failing persistence service; retry after the TTL.
    sessionCreatedCache = { at: now, map: sessionCreatedCache.map }
    return sessionCreatedCache.map
  }
}

/** Public shape of the per-session observer summary used by the DSH sidebar. */
function observerSessionMeta(map: Record<string, number>): Record<string, { created_at: number }> {
  const out: Record<string, { created_at: number }> = {}
  for (const [id, createdAt] of Object.entries(map)) out[id] = { created_at: createdAt }
  return out
}

/** Read the optional `?session=` query parameter (empty means all sessions). */
function querySession(req: IncomingMessage): string | undefined {
  try {
    const url = new URL(req.url ?? '/', 'http://localhost')
    const raw = url.searchParams.get('session')?.trim()
    return raw ? raw : undefined
  } catch {
    return undefined
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asObject(value: unknown): TomlObject {
  return isObject(value) ? (value as TomlObject) : {}
}

function stringValue(value: unknown): string | undefined {
  return typeof value === 'string' ? value.trim() : undefined
}

function boolValue(value: unknown): boolean | undefined {
  return typeof value === 'boolean' ? value : undefined
}

function numberValue(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

function intValue(value: unknown): number | undefined {
  const n = numberValue(value)
  return n !== undefined && Number.isInteger(n) ? n : undefined
}

function sendJson(res: ServerResponse, status: number, value: unknown): void {
  const body = JSON.stringify(value)
  res.statusCode = status
  res.setHeader('content-type', 'application/json; charset=utf-8')
  res.setHeader('cache-control', 'no-store')
  res.setHeader('x-content-type-options', 'nosniff')
  res.end(body)
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = []
    let total = 0
    req.on('data', (chunk: Buffer) => {
      total += chunk.length
      if (total > MAX_BODY_BYTES) {
        reject(new Error('请求体过大'))
        req.destroy()
        return
      }
      chunks.push(chunk)
    })
    req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')))
    req.on('error', reject)
  })
}

function readJsonBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  if (req.method !== 'POST' && req.method !== 'PUT') return Promise.resolve({})
  const essence = String(req.headers['content-type'] ?? '').split(';', 1)[0]?.trim().toLowerCase()
  if (essence !== 'application/json') {
    return Promise.reject(new Error('content-type 必须为 application/json'))
  }
  return readBody(req).then(text => {
    if (!text.trim()) return {}
    try {
      const value = JSON.parse(text) as unknown
      if (!isObject(value)) throw new Error('请求 JSON 必须是对象')
      return value
    } catch (error) {
      throw error instanceof SyntaxError ? new Error('请求 JSON 格式错误') : error
    }
  })
}

function readRawToml(path: string): TomlObject {
  if (!existsSync(path)) return {}
  try {
    return parseToml(readFileSync(path, 'utf8'))
  } catch (error) {
    throw new Error(`无法读取配置文件 ${path}：${(error as Error).message}`)
  }
}

function writePrivateFileAtomic(path: string, text: string): void {
  const dir = dirname(path)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const tmp = join(dir, `.${Date.now()}-${Math.random().toString(16).slice(2)}.tmp`)
  writeFileSync(tmp, text, { encoding: 'utf8', mode: 0o600 })
  try {
    renameSync(tmp, path)
    chmodSync(path, 0o600)
  } catch (error) {
    try { unlinkSync(tmp) } catch { /* ignore */ }
    throw error
  }
}

function fileInfo(path: string): { path: string; exists: boolean; size?: number; updated_at?: string } {
  try {
    const info = statSync(path)
    return { path, exists: true, size: info.size, updated_at: info.mtime.toISOString() }
  } catch {
    return { path, exists: false }
  }
}

function sanitizedProvider(provider: AppConfig['providers'][string]) {
  return {
    kind: provider.kind,
    base_url: provider.base_url,
    api_key_env: provider.api_key_env,
    api_key_configured: Boolean(provider.api_key || (provider.api_key_env && process.env[provider.api_key_env])),
    timeout_secs: provider.timeout_secs,
  }
}

function sanitizedFingerprint(runtime: PluginRuntime) {
  const fp = runtime.config.fingerprint
  const copy: Record<string, unknown> = {
    mode: fp.mode,
    base_url: fp.base_url,
    api_key_env: fp.api_key_env,
    api_key_configured: Boolean(fp.api_key || (fp.api_key_env && process.env[fp.api_key_env])),
    model: fp.model,
    timeout_secs: fp.timeout_secs,
    kb_path: fp.kb_path,
    index_path: fp.index_path,
    min_score: fp.min_score,
    max_candidates: fp.max_candidates,
    fusion: fp.fusion,
    kb_share_allowed: fp.kb_share_allowed,
  }
  return copy
}

function sanitizedDialogue(runtime: PluginRuntime) {
  const d = runtime.config.dialogue
  return {
    base_url: d.base_url,
    api_key_env: d.api_key_env,
    api_key_configured: Boolean(d.api_key || (d.api_key_env && process.env[d.api_key_env])),
    small_model: d.small_model,
    reasoning_model: d.reasoning_model,
    timeout_secs: d.timeout_secs,
  }
}

function sanitizedSearch(runtime: PluginRuntime) {
  const s = runtime.config.search
  return {
    provider: s.provider,
    base_url: s.base_url,
    api_key_env: s.api_key_env,
    api_key_configured: Boolean(s.api_key || (s.api_key_env && process.env[s.api_key_env])),
    timeout_secs: s.timeout_secs,
    max_results: s.max_results,
    count: s.count,
    need_content: s.need_content,
    rewrite_query: s.rewrite_query,
    event_terms: s.event_terms,
    ori_question: s.ori_question,
    localization: s.localization,
  }
}

function roleSummary(runtime: PluginRuntime) {
  const roles = ['workflow_main', 'exploration', 'dialogue_organizer', 'dialogue_reasoning', 'embedding'] as const
  const out: Record<string, unknown> = {}
  for (const role of roles) {
    const target = runtime.config.roles[role]
    try {
      const resolved = runtime.router.resolveRole(role)
      out[role] = {
        target: target ?? null,
        ok: true,
        models: resolved.members.map(member => ({
          name: member.modelName,
          provider: member.providerName,
          model: member.model.model,
        })),
      }
    } catch (error) {
      out[role] = {
        target: target ?? null,
        ok: false,
        error: (error as Error).message,
      }
    }
  }
  return out
}

async function buildState(holder: RuntimeHolder, sessionId?: string, webCtx?: unknown) {
  const runtime = holder.runtime
  const configDir = runtime.loaded.configDir
  const fingerprintStatus = runtime.fingerprint.localStatus()
  const serviceConfig = runtime.config.embedding_service
  const serviceHealthy = await runtime.embeddingService.probeHealth(serviceConfig)
  const observerView = runtime.observer.view(sessionId)
  const createdMap = await sessionCreatedMap(webCtx)
  const toolsAvailability: Record<string, boolean> = {
    fingerprint: runtime.fingerprint.isConfigured(),
    dialogue: runtime.dialogue.isConfigured(),
    search: runtime.search.isConfigured(),
  }
  const toolsViews = runtime.tools.statusViews(toolsAvailability)
  const localTools = Object.entries(runtime.tools.layerConfig().cli_tools).map(([id, cfg]) => ({
    id,
    ...cfg,
  }))
  return {
    ok: true,
    configDir,
    files: {
      config: fileInfo(runtime.loaded.configFile),
      tools: fileInfo(join(configDir, 'tools.toml')),
      kb: fileInfo(runtime.config.fingerprint.kb_path),
    },
    fingerprint: {
      config: sanitizedFingerprint(runtime),
      backend: runtime.fingerprint.backendName(),
      configured: runtime.fingerprint.isConfigured(),
      ok: fingerprintStatus.ok,
      status: fingerprintStatus.status,
      loaded_status: runtime.fingerprint.kbLoadStatus(),
      service: runtime.embeddingService.status(serviceConfig, serviceHealthy),
      service_config: {
        enabled: serviceConfig.enabled,
        auto_start: serviceConfig.auto_start,
        host: serviceConfig.host,
        port: serviceConfig.port,
        python_path: serviceConfig.python_path ?? null,
        script_path: serviceConfig.script_path ?? null,
        extra_args: serviceConfig.extra_args,
        start_timeout_secs: serviceConfig.start_timeout_secs,
      },
    },
    search: {
      config: sanitizedSearch(runtime),
      provider: runtime.search.providerName(),
      configured: runtime.search.isConfigured(),
    },
    dialogue: {
      config: sanitizedDialogue(runtime),
      configured: runtime.dialogue.isConfigured(),
    },
    guidance: {
      enabled: runtime.config.guidance.enabled,
      extra: runtime.config.guidance.extra ?? '',
    },
    models: {
      providers: Object.entries(runtime.config.providers).map(([id, provider]) => ({
        id,
        ...sanitizedProvider(provider),
      })),
      models: Object.entries(runtime.config.models).map(([id, model]) => ({ id, ...model })),
      pools: Object.entries(runtime.config.pools).map(([id, pool]) => ({ id, ...pool })),
      roles: runtime.config.roles,
      role_status: roleSummary(runtime),
    },
    tools: {
      config_path: runtime.tools.sourcePath ?? join(configDir, 'tools.toml'),
      warnings: runtime.tools.warnings,
      builtin_names: [...BUILTIN_TOOL_NAMES],
      disabled_builtins: runtime.tools.layerConfig().settings.disabled_builtins,
      cli_tools: localTools,
      views: toolsViews,
      available: toolsAvailability,
    },
    observer: {
      session_id: sessionId,
      counts: observerView.counts,
      candidates: observerView.candidates,
      buckets: observerView.buckets,
      session_meta: observerSessionMeta(createdMap),
    },
    counts: {
      providers: Object.keys(runtime.config.providers).length,
      models: Object.keys(runtime.config.models).length,
      pools: Object.keys(runtime.config.pools).length,
      tools: toolsViews.length,
      cli_tools: localTools.length,
      candidates: observerView.counts.total,
    },
  }
}

function removeIfBlank(section: TomlObject, key: string, value: unknown): void {
  if (typeof value === 'string') {
    const trimmed = value.trim()
    if (trimmed) section[key] = trimmed
    else delete section[key]
  }
}

function sanitizeProviderInput(
  input: Record<string, unknown>,
  existing: TomlObject,
): [string, TomlObject] | undefined {
  const id = stringValue(input.id)
  if (!id) throw new Error('provider id 不能为空')
  if (!/^[A-Za-z0-9_-]+$/.test(id)) throw new Error(`provider id 非法：${id}`)
  const next: TomlObject = { ...existing }
  const kind = stringValue(input.kind)
  next.kind = kind || 'openai_compatible'
  const baseUrl = stringValue(input.base_url)
  if (!baseUrl) throw new Error(`providers.${id}.base_url 不能为空`)
  if (!/^https?:\/\//i.test(baseUrl)) throw new Error(`providers.${id}.base_url 不是有效的 http/https URL`)
  next.base_url = baseUrl
  removeIfBlank(next, 'api_key_env', input.api_key_env)
  const timeout = intValue(input.timeout_secs)
  if (timeout !== undefined) {
    if (timeout <= 0) throw new Error(`providers.${id}.timeout_secs 必须大于 0`)
    next.timeout_secs = timeout
  } else if (next.timeout_secs === undefined) {
    next.timeout_secs = 60
  }
  if (input.clear_api_key === true) delete next.api_key
  else if (typeof input.api_key === 'string' && input.api_key.trim()) next.api_key = input.api_key.trim()
  return [id, next]
}

function applyFingerprintUpdate(root: TomlObject, input: unknown): void {
  if (!isObject(input)) return
  const section: TomlObject = { ...asObject(root.fingerprint) }
  if (input.mode !== undefined) {
    const mode = stringValue(input.mode)
    if (!mode) throw new Error('fingerprint.mode 不能为空')
    if (!['local', 'embedding', 'local_model', 'unconfigured'].includes(mode)) {
      throw new Error(`fingerprint.mode 非法：${mode}`)
    }
    section.mode = mode
  }
  removeIfBlank(section, 'kb_path', input.kb_path)
  removeIfBlank(section, 'index_path', input.index_path)
  removeIfBlank(section, 'base_url', input.base_url)
  removeIfBlank(section, 'model', input.model)
  removeIfBlank(section, 'api_key_env', input.api_key_env)
  if (input.min_score !== undefined) {
    const n = numberValue(input.min_score)
    if (n === undefined || n < 0 || n > 1) throw new Error('fingerprint.min_score 必须在 0 到 1 之间')
    section.min_score = n
  }
  if (input.max_candidates !== undefined) {
    const n = intValue(input.max_candidates)
    if (n === undefined || n <= 0) throw new Error('fingerprint.max_candidates 必须大于 0')
    section.max_candidates = n
  }
  if (input.timeout_secs !== undefined) {
    const n = intValue(input.timeout_secs)
    if (n === undefined || n <= 0) throw new Error('fingerprint.timeout_secs 必须大于 0')
    section.timeout_secs = n
  }
  if (input.fusion !== undefined) {
    const b = boolValue(input.fusion)
    if (b === undefined) throw new Error('fingerprint.fusion 必须是布尔值')
    section.fusion = b
  }
  if (input.kb_share_allowed !== undefined) {
    const b = boolValue(input.kb_share_allowed)
    if (b === undefined) throw new Error('fingerprint.kb_share_allowed 必须是布尔值')
    section.kb_share_allowed = b
  }
  if (input.clear_api_key === true) delete section.api_key
  else if (typeof input.api_key === 'string' && input.api_key.trim()) section.api_key = input.api_key.trim()
  root.fingerprint = section
}

function applyDialogueUpdate(root: TomlObject, input: unknown): void {
  if (!isObject(input)) return
  const section: TomlObject = { ...asObject(root.dialogue) }
  removeIfBlank(section, 'base_url', input.base_url)
  removeIfBlank(section, 'api_key_env', input.api_key_env)
  removeIfBlank(section, 'small_model', input.small_model)
  removeIfBlank(section, 'reasoning_model', input.reasoning_model)
  if (input.timeout_secs !== undefined) {
    const n = intValue(input.timeout_secs)
    if (n === undefined || n <= 0) throw new Error('dialogue.timeout_secs 必须大于 0')
    section.timeout_secs = n
  }
  if (input.clear_api_key === true) delete section.api_key
  else if (typeof input.api_key === 'string' && input.api_key.trim()) section.api_key = input.api_key.trim()
  root.dialogue = section
}

function applyEmbeddingServiceUpdate(root: TomlObject, input: unknown): void {
  if (!isObject(input)) return
  const section: TomlObject = { ...asObject(root.embedding_service) }
  if (input.enabled !== undefined) {
    const b = boolValue(input.enabled)
    if (b === undefined) throw new Error('embedding_service.enabled 必须是布尔值')
    section.enabled = b
  }
  if (input.auto_start !== undefined) {
    const b = boolValue(input.auto_start)
    if (b === undefined) throw new Error('embedding_service.auto_start 必须是布尔值')
    section.auto_start = b
  }
  removeIfBlank(section, 'python_path', input.python_path)
  removeIfBlank(section, 'script_path', input.script_path)
  if (input.host !== undefined) {
    const host = stringValue(input.host) ?? ''
    if (!host) delete section.host
    else {
      if (!['127.0.0.1', 'localhost', '::1'].includes(host)) {
        throw new Error('embedding_service.host 仅允许 loopback 地址')
      }
      section.host = host
    }
  }
  if (input.port !== undefined) {
    const n = intValue(input.port)
    if (n === undefined || n < 1 || n > 65535) throw new Error('embedding_service.port 必须在 1..65535')
    section.port = n
  }
  if (input.start_timeout_secs !== undefined) {
    const n = intValue(input.start_timeout_secs)
    if (n === undefined || n < 1 || n > 600) throw new Error('embedding_service.start_timeout_secs 必须在 1..600')
    section.start_timeout_secs = n
  }
  if (input.extra_args !== undefined) {
    if (!Array.isArray(input.extra_args)) throw new Error('embedding_service.extra_args 必须是字符串数组')
    const args = input.extra_args.filter((item): item is string => typeof item === 'string')
    if (args.length) section.extra_args = args
    else delete section.extra_args
  }
  root.embedding_service = section
}

function applyGuidanceUpdate(root: TomlObject, input: unknown): void {
  if (!isObject(input)) return
  const section: TomlObject = { ...asObject(root.guidance) }
  if (input.enabled !== undefined) {
    const b = boolValue(input.enabled)
    if (b === undefined) throw new Error('guidance.enabled 必须是布尔值')
    section.enabled = b
  }
  removeIfBlank(section, 'extra', input.extra)
  root.guidance = section
}

function applySearchUpdate(root: TomlObject, input: unknown): void {
  if (!isObject(input)) return
  const section: TomlObject = { ...asObject(root.search) }
  if (input.provider !== undefined) {
    const raw = typeof input.provider === 'string' ? input.provider.trim() : undefined
    if (!raw) delete section.provider
    else {
      const parsed = parseSearchProvider(raw)
      if (!parsed) throw new Error(`search.provider 非法：${raw}`)
      section.provider = parsed
    }
  }
  removeIfBlank(section, 'base_url', input.base_url)
  removeIfBlank(section, 'api_key_env', input.api_key_env)
  removeIfBlank(section, 'ori_question', input.ori_question)
  removeIfBlank(section, 'localization', input.localization)
  if (input.timeout_secs !== undefined) {
    const n = intValue(input.timeout_secs)
    if (n === undefined || n <= 0) throw new Error('search.timeout_secs 必须大于 0')
    section.timeout_secs = n
  }
  if (input.max_results !== undefined) {
    const n = intValue(input.max_results)
    if (n === undefined || n < 0) throw new Error('search.max_results 必须是非负整数')
    section.max_results = n
  }
  if (input.count !== undefined) {
    const n = intValue(input.count)
    if (n === undefined || n < 0) throw new Error('search.count 必须是非负整数')
    section.count = n
  }
  if (input.need_content !== undefined) {
    const b = boolValue(input.need_content)
    if (b === undefined) throw new Error('search.need_content 必须是布尔值')
    section.need_content = b
  }
  if (input.rewrite_query !== undefined) {
    const b = boolValue(input.rewrite_query)
    if (b === undefined) throw new Error('search.rewrite_query 必须是布尔值')
    section.rewrite_query = b
  }
  if (input.event_terms !== undefined) {
    if (!Array.isArray(input.event_terms)) throw new Error('search.event_terms 必须是字符串数组')
    const terms: string[] = []
    for (const item of input.event_terms) {
      if (typeof item !== 'string') throw new Error('search.event_terms 必须是字符串数组')
      if (item.trim()) terms.push(item.trim())
    }
    section.event_terms = terms
  }
  if (input.clear_api_key === true) delete section.api_key
  else if (typeof input.api_key === 'string' && input.api_key.trim()) section.api_key = input.api_key.trim()
  root.search = section
}

function applyCatalogUpdate(root: TomlObject, input: Record<string, unknown>): void {
  if (Array.isArray(input.providers)) {
    const existingProviders = asObject(root.providers)
    const nextProviders: TomlObject = {}
    for (const item of input.providers) {
      if (!isObject(item)) throw new Error('providers 条目必须是对象')
      const id = stringValue(item.id)
      if (!id) throw new Error('provider id 不能为空')
      const pair = sanitizeProviderInput(item, asObject(existingProviders[id]))
      if (pair) nextProviders[pair[0]] = pair[1]
    }
    root.providers = nextProviders
  }
  if (Array.isArray(input.models)) {
    const existingModels = asObject(root.models)
    const nextModels: TomlObject = {}
    for (const item of input.models) {
      if (!isObject(item)) throw new Error('models 条目必须是对象')
      const id = stringValue(item.id)
      if (!id) throw new Error('model id 不能为空')
      const provider = stringValue(item.provider)
      const model = stringValue(item.model)
      if (!provider) throw new Error(`models.${id}.provider 不能为空`)
      if (!model) throw new Error(`models.${id}.model 不能为空`)
      const next: TomlObject = { ...asObject(existingModels[id]) }
      next.provider = provider
      next.model = model
      if (item.temperature !== undefined) {
        const n = numberValue(item.temperature)
        if (n === undefined) throw new Error(`models.${id}.temperature 必须是数值`)
        next.temperature = n
      }
      if (item.max_tokens !== undefined) {
        if (item.max_tokens === null || item.max_tokens === '') delete next.max_tokens
        else {
          const n = intValue(item.max_tokens)
          if (n === undefined || n <= 0) throw new Error(`models.${id}.max_tokens 必须是正整数`)
          next.max_tokens = n
        }
      }
      if (item.context_length !== undefined) {
        if (item.context_length === null || item.context_length === '') delete next.context_length
        else {
          const n = intValue(item.context_length)
          if (n === undefined || n <= 0) throw new Error(`models.${id}.context_length 必须是正整数`)
          next.context_length = n
        }
      }
      if (item.reasoning_effort !== undefined) {
        const effort = stringValue(item.reasoning_effort)
        if (effort) next.reasoning_effort = effort
        else delete next.reasoning_effort
      }
      if (item.timeout_secs !== undefined) {
        const n = intValue(item.timeout_secs)
        if (n === undefined || n <= 0) throw new Error(`models.${id}.timeout_secs 必须大于 0`)
        next.timeout_secs = n
      }
      next.input_cost_per_1k = numberValue(item.input_cost_per_1k) ?? next.input_cost_per_1k ?? 0
      next.output_cost_per_1k = numberValue(item.output_cost_per_1k) ?? next.output_cost_per_1k ?? 0
      nextModels[id] = next
    }
    root.models = nextModels
  }
  if (Array.isArray(input.pools)) {
    const nextPools: TomlObject = {}
    for (const item of input.pools) {
      if (!isObject(item)) throw new Error('pools 条目必须是对象')
      const id = stringValue(item.id)
      if (!id) throw new Error('pool id 不能为空')
      const members = Array.isArray(item.members)
        ? item.members
            .filter((member): member is string => typeof member === 'string' && member.trim().length > 0)
            .map(member => member.trim())
        : []
      nextPools[id] = { members }
    }
    root.pools = nextPools
  }
  if (isObject(input.roles)) {
    const existingRoles = asObject(root.roles)
    const nextRoles: TomlObject = { ...existingRoles }
    for (const role of ['workflow_main', 'exploration', 'dialogue_organizer', 'dialogue_reasoning', 'embedding']) {
      if (Object.hasOwn(input.roles, role)) {
        const value = input.roles[role]
        if (typeof value === 'string' && value.trim()) nextRoles[role] = value.trim()
        else delete nextRoles[role]
      }
    }
    root.roles = nextRoles
  }
}

async function updateConfig(holder: RuntimeHolder, body: Record<string, unknown>, sessionId?: string): Promise<Record<string, unknown>> {
  const configPath = join(holder.configDir, 'config.toml')
  const root = readRawToml(configPath)
  const oldText = existsSync(configPath) ? readFileSync(configPath, 'utf8') : null
  if (body.fingerprint !== undefined) applyFingerprintUpdate(root, body.fingerprint)
  if (body.dialogue !== undefined) applyDialogueUpdate(root, body.dialogue)
  if (body.search !== undefined) applySearchUpdate(root, body.search)
  if (body.embedding_service !== undefined) applyEmbeddingServiceUpdate(root, body.embedding_service)
  if (body.guidance !== undefined) applyGuidanceUpdate(root, body.guidance)
  applyCatalogUpdate(root, body)
  const text = stringifyToml(root)
  writePrivateFileAtomic(configPath, text)
  try {
    reloadRuntime(holder)
  } catch (error) {
    if (oldText === null) {
      try { unlinkSync(configPath) } catch { /* ignore */ }
    } else {
      writePrivateFileAtomic(configPath, oldText)
    }
    try { reloadRuntime(holder) } catch { /* ignore */ }
    throw error
  }
  try {
    const runtime = holder.runtime
    if (shouldAutoStart(runtime.config.fingerprint, runtime.config.embedding_service)) {
      void runtime.embeddingService
        .ensureStarted(runtime.config.embedding_service)
        .catch(() => undefined)
    }
  } catch {
    // A save must succeed even when auto-start cannot be scheduled.
  }
  return buildState(holder, sessionId)
}

function normalizeSubmittedCliTool(input: unknown): [string, CliToolConfig] {
  if (!isObject(input)) throw new Error('cli_tools 条目必须是对象')
  const id = stringValue(input.id)
  if (!id) throw new Error('工具 id 不能为空')
  const defaults: CliToolConfig = {
    title: '',
    description: '',
    scope: 'local',
    path: '',
    args_template: '',
    timeout_secs: 60,
    requires_materials: true,
    use_sudo: false,
    enabled: true,
    tags: [],
  }
  const cfg: CliToolConfig = {
    ...defaults,
    title: typeof input.title === 'string' ? input.title : '',
    description: typeof input.description === 'string' ? input.description : '',
    scope: typeof input.scope === 'string' ? input.scope : 'local',
    path: typeof input.path === 'string' ? input.path : '',
    args_template: typeof input.args_template === 'string' ? input.args_template : '',
    prompt_usage: typeof input.prompt_usage === 'string' ? input.prompt_usage : undefined,
    timeout_secs: intValue(input.timeout_secs) ?? 60,
    requires_materials: boolValue(input.requires_materials) ?? true,
    use_sudo: boolValue(input.use_sudo) ?? false,
    enabled: boolValue(input.enabled) ?? true,
    tags: Array.isArray(input.tags)
      ? input.tags.filter((tag): tag is string => typeof tag === 'string')
      : [],
  }
  const normalized = normalizeCliConfig(cfg)
  validateCliConfig(id, normalized)
  return [id, normalized]
}

async function updateTools(holder: RuntimeHolder, body: Record<string, unknown>, sessionId?: string): Promise<Record<string, unknown>> {
  const toolsPath = join(holder.configDir, 'tools.toml')
  const root = readRawToml(toolsPath)
  const oldText = existsSync(toolsPath) ? readFileSync(toolsPath, 'utf8') : null
  const existingCli = asObject(root.cli_tools)
  const settings = { ...asObject(root.settings) }
  if (isObject(body.settings)) {
    const disabled = body.settings.disabled_builtins
    if (Array.isArray(disabled)) {
      settings.disabled_builtins = disabled.filter((item): item is string => typeof item === 'string')
    }
  }
  const nextCli: TomlObject = {}
  for (const [id, raw] of Object.entries(existingCli)) {
    const entry = asObject(raw)
    if (stringValue(entry.scope) === 'remote') {
      nextCli[id] = entry
    }
  }
  if (Array.isArray(body.cli_tools)) {
    for (const item of body.cli_tools) {
      const [id, cfg] = normalizeSubmittedCliTool(item)
      const out: TomlObject = {
        title: cfg.title,
        description: cfg.description,
        scope: 'local',
        path: cfg.path,
        args_template: cfg.args_template,
        timeout_secs: cfg.timeout_secs,
        requires_materials: cfg.requires_materials,
        use_sudo: cfg.use_sudo,
        enabled: cfg.enabled,
        tags: cfg.tags,
      }
      if (cfg.prompt_usage) out.prompt_usage = cfg.prompt_usage
      nextCli[id] = out
    }
  }
  root.settings = settings
  root.cli_tools = nextCli
  const text = stringifyToml(root)
  writePrivateFileAtomic(toolsPath, text)
  try {
    reloadRuntime(holder)
  } catch (error) {
    if (oldText === null) {
      try { unlinkSync(toolsPath) } catch { /* ignore */ }
    } else {
      writePrivateFileAtomic(toolsPath, oldText)
    }
    try { reloadRuntime(holder) } catch { /* ignore */ }
    throw error
  }
  return buildState(holder, sessionId)
}

export function registerPanelRoutes(webCtx: unknown, holder: RuntimeHolder): () => void {
  const ctx = webCtx as {
    effect: (fn: () => () => void, label?: string) => unknown
    get?: (key: string) => unknown
    webServer: {
      register: (route: {
        kind: 'prefix' | 'exact'
        path: string
        auth: 'required'
        handler: (req: IncomingMessage, res: ServerResponse, peer?: unknown) => void | Promise<void>
      }) => () => void
    }
  }
  return ctx.effect(() => {
    return ctx.webServer.register({
      kind: 'prefix',
      path: API_PREFIX,
      auth: 'required',
      handler: async (req, res, peer) => {
        const principal = (peer as { principal?: { kind?: string } } | undefined)?.principal
        if (principal?.kind !== 'owner') {
          sendJson(res, 403, { ok: false, error: '需要本机所有者权限' })
          return
        }
        const method = req.method ?? 'GET'
        const pathname = new URL(req.url ?? '/', 'http://localhost').pathname
        const route = pathname === API_PREFIX ? '' : pathname.slice(API_PREFIX.length)
        try {
          if (method === 'GET' && route === '/state') {
            sendJson(res, 200, await buildState(holder, querySession(req), ctx))
            return
          }
          if (method === 'POST' && route === '/service/start') {
            const runtime = holder.runtime
            await runtime.embeddingService.start(runtime.config.embedding_service)
            sendJson(res, 200, await buildState(holder, querySession(req), ctx))
            return
          }
          if (method === 'POST' && route === '/service/stop') {
            await holder.runtime.embeddingService.stop()
            sendJson(res, 200, await buildState(holder, querySession(req), ctx))
            return
          }
          if (method === 'POST' && route === '/service/health') {
            const runtime = holder.runtime
            const healthy = await runtime.embeddingService.probeHealth(runtime.config.embedding_service)
            sendJson(res, 200, {
              ok: true,
              healthy,
              status: runtime.embeddingService.status(runtime.config.embedding_service, healthy),
            })
            return
          }
          if (method === 'POST' && route === '/reload') {
            reloadRuntime(holder)
            sendJson(res, 200, await buildState(holder, querySession(req), ctx))
            return
          }
          if (method === 'PUT' && route === '/config') {
            const body = await readJsonBody(req)
            sendJson(res, 200, await updateConfig(holder, body, querySession(req)))
            return
          }
          if (method === 'PUT' && route === '/tools') {
            const body = await readJsonBody(req)
            sendJson(res, 200, await updateTools(holder, body, querySession(req)))
            return
          }
          if (method === 'POST' && route === '/test/search') {
            const body = await readJsonBody(req)
            const query = typeof body.query === 'string' ? body.query : ''
            const markers = Array.isArray(body.private_markers)
              ? body.private_markers.filter((item): item is string => typeof item === 'string')
              : []
            const outcome = await holder.runtime.search.search({
              query,
              share: makeSharePolicy(markers),
            })
            sendJson(res, 200, { ok: true, outcome })
            return
          }
          if (method === 'POST' && route === '/test/fingerprint') {
            const body = await readJsonBody(req)
            const text = typeof body.text === 'string' ? body.text : ''
            const markers = Array.isArray(body.private_markers)
              ? body.private_markers.filter((item): item is string => typeof item === 'string')
              : []
            const result = await holder.runtime.fingerprint.matchText(text, makeSharePolicy(markers))
            sendJson(res, 200, { ok: true, result })
            return
          }
          if (method === 'POST' && route === '/test/dialogue') {
            const body = await readJsonBody(req)
            const markers = Array.isArray(body.private_markers)
              ? body.private_markers.filter((item): item is string => typeof item === 'string')
              : []
            const outcome = await holder.runtime.dialogue.consult({
              question: typeof body.question === 'string' ? body.question : '',
              context: typeof body.context === 'string' ? body.context : '',
              share: makeSharePolicy(markers),
            })
            sendJson(res, 200, { ok: true, outcome })
            return
          }
          if (method === 'POST' && route === '/tools/preview') {
            const body = await readJsonBody(req)
            const name = stringValue(body.name) ?? ''
            const input = isObject(body.input) ? body.input : {}
            try {
              const spec = holder.runtime.tools.resolveTool(name)
              if (spec.source !== 'cli') throw new Error('仅 CLI 工具支持命令预览')
              const command = holder.runtime.tools.renderCommand(spec, input)
              sendJson(res, 200, { ok: true, command })
            } catch (error) {
              sendJson(res, 200, { ok: false, error: (error as Error).message })
            }
            return
          }
          if (method === 'GET' && route === '/observer/summary') {
            holder.runtime.observer.refresh()
            const summary = holder.runtime.observer.summary()
            const created = await sessionCreatedMap(ctx)
            sendJson(res, 200, {
              ok: true,
              generated_at: new Date().toISOString(),
              counts: summary.counts,
              sessions: summary.sessions,
              session_meta: observerSessionMeta(created),
            })
            return
          }
          if (method === 'GET' && route === '/observer') {
            holder.runtime.observer.refresh()
            const sessionId = querySession(req)
            const view = holder.runtime.observer.view(sessionId)
            const created = await sessionCreatedMap(ctx)
            sendJson(res, 200, {
              ok: true,
              session_id: view.session_id,
              counts: view.counts,
              candidates: view.candidates,
              buckets: view.buckets,
              session_meta: observerSessionMeta(created),
            })
            return
          }
          if (method === 'POST' && route === '/observer/decision') {
            const body = await readJsonBody(req)
            const id = stringValue(body.id) ?? ''
            const status = stringValue(body.status) ?? ''
            if (!['pending', 'confirmed', 'excluded'].includes(status)) {
              throw new Error('status 必须是 pending/confirmed/excluded')
            }
            // A pinned/current session view passes its bucket; the aggregate
            // view omits it and the decision applies to every bucket holding
            // this normalized value (same candidate id across sessions).
            const sessionId = stringValue(body.session_id) ?? querySession(req)
            const updated = holder.runtime.observer.decide(
              id,
              status as 'pending' | 'confirmed' | 'excluded',
              stringValue(body.note),
              sessionId,
            )
            if (!updated) {
              sendJson(res, 404, { ok: false, error: '候选不存在' })
              return
            }
            const view = holder.runtime.observer.view(sessionId)
            sendJson(res, 200, {
              ok: true,
              candidate: updated,
              counts: view.counts,
              candidates: view.candidates,
              session_id: view.session_id,
            })
            return
          }
          if (method === 'POST' && route === '/observer/ingest') {
            const body = await readJsonBody(req)
            const text = typeof body.text === 'string' ? body.text : ''
            const sessionId = stringValue(body.session_id) ?? querySession(req)
            const store = holder.runtime.observer.store(sessionId)
            const results = store.ingestToolResult({
              toolName: stringValue(body.tool_name) ?? 'manual',
              callId: stringValue(body.call_id),
              sessionId,
              text,
            })
            sendJson(res, 200, {
              ok: true,
              session_id: sessionId,
              results,
              counts: store.counts(),
              candidates: store.list(),
            })
            return
          }
          if (method === 'POST' && route === '/observer/clear') {
            const body = await readJsonBody(req)
            const status = stringValue(body.status)
            const filter = status === 'pending' || status === 'confirmed' || status === 'excluded' ? status : undefined
            // `all: true` (the aggregate view) clears every bucket; otherwise the
            // named session bucket is cleared. Without either, the global bucket.
            if (body.all === true) {
              const removed = holder.runtime.observer.clearAll(filter)
              const view = holder.runtime.observer.view()
              sendJson(res, 200, {
                ok: true,
                removed,
                counts: view.counts,
                candidates: view.candidates,
                buckets: view.buckets,
              })
              return
            }
            const sessionId = stringValue(body.session_id) ?? querySession(req)
            const store = holder.runtime.observer.store(sessionId)
            const removed = store.clear(filter)
            sendJson(res, 200, {
              ok: true,
              session_id: sessionId,
              removed,
              counts: store.counts(),
              candidates: store.list(),
              buckets: holder.runtime.observer.view(sessionId).buckets,
            })
            return
          }
          sendJson(res, 404, { ok: false, error: '未找到接口' })
        } catch (error) {
          sendJson(res, 400, { ok: false, error: error instanceof Error ? error.message : String(error) })
        }
      },
    })
  }, 'baton-layers: panel API')
}

export { API_PREFIX, createRuntime, writePrivateFileAtomic, readJsonBody, buildState, updateConfig, updateTools }
