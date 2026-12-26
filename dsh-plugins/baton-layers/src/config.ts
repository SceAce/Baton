import { existsSync, readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { isAbsolute, join, resolve } from 'node:path'
import { parseToml, type TomlObject } from './toml.ts'
import type {
  AppConfig,
  DialogueConfig,
  FingerprintConfig,
  FingerprintMode,
  ModelConfig,
  PoolConfig,
  ProviderConfig,
  RoleConfig,
  SearchConfig,
} from './types.ts'
import { defaultSearchConfig, parseSearchProvider } from './search.ts'
import { defaultEmbeddingServiceConfig, normalizeEmbeddingServiceConfig } from './service.ts'
import { nonEmpty } from './util.ts'

/** Default plugin config root: `$DSH_HOME/config/baton-layers` (or `~/.dsh/...`). */
export function resolveConfigDir(explicit?: string): string {
  const configured = nonEmpty(explicit) ?? nonEmpty(process.env.BATON_LAYERS_CONFIG_DIR)
  if (configured) return resolve(expandHome(configured))
  const home = nonEmpty(process.env.DSH_HOME) ?? join(homedir(), '.dsh')
  return join(resolve(expandHome(home)), 'config', 'baton-layers')
}

export function expandHome(path: string): string {
  if (path === '~') return homedir()
  if (path.startsWith('~/')) return join(homedir(), path.slice(2))
  return path
}

function resolveConfigPath(configDir: string, value: string | undefined, fallback: string): string {
  const raw = nonEmpty(value) ?? fallback
  return isAbsolute(raw) ? raw : resolve(configDir, raw)
}

function obj(value: unknown): TomlObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as TomlObject)
    : {}
}

function str(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value.trim() : undefined
}

function num(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

function int(value: unknown): number | undefined {
  const n = num(value)
  return n !== undefined && Number.isInteger(n) ? n : undefined
}

function bool(value: unknown): boolean | undefined {
  return typeof value === 'boolean' ? value : undefined
}

function parseMode(raw: string | undefined): FingerprintMode {
  switch ((raw ?? '').trim().toLowerCase()) {
    case 'embedding':
    case 'service':
      return 'embedding'
    case 'local_model':
    case 'local-model':
    case 'localmodel':
      return 'local_model'
    case 'unconfigured':
    case 'none':
      return 'unconfigured'
    case '':
    case 'local':
    default:
      return 'local'
  }
}

export function defaultFingerprintConfig(): FingerprintConfig {
  return {
    mode: 'local',
    timeout_secs: 30,
    kb_path: 'data/knowledge.jsonl',
    min_score: 0.28,
    max_candidates: 3,
    fusion: false,
    kb_share_allowed: false,
  }
}

export function defaultDialogueConfig(): DialogueConfig {
  return { timeout_secs: 60 }
}

export function defaultAppConfig(): AppConfig {
  return {
    providers: {},
    models: {},
    pools: {},
    roles: {},
    fingerprint: defaultFingerprintConfig(),
    dialogue: defaultDialogueConfig(),
    search: defaultSearchConfig(),
    embedding_service: normalizeEmbeddingServiceConfig({}),
    guidance: { enabled: true },
  }
}

function parseProvider(raw: TomlObject): ProviderConfig {
  const baseUrl = str(raw.base_url) ?? ''
  return {
    kind: str(raw.kind) ?? 'openai_compatible',
    base_url: baseUrl,
    api_key: str(raw.api_key),
    api_key_env: str(raw.api_key_env),
    timeout_secs: int(raw.timeout_secs) ?? 60,
  }
}

function parseModel(raw: TomlObject): ModelConfig {
  return {
    provider: str(raw.provider) ?? '',
    model: str(raw.model) ?? '',
    temperature: num(raw.temperature) ?? 0.1,
    max_tokens: int(raw.max_tokens),
    context_length: int(raw.context_length),
    reasoning_effort: str(raw.reasoning_effort),
    input_cost_per_1k: num(raw.input_cost_per_1k) ?? 0,
    output_cost_per_1k: num(raw.output_cost_per_1k) ?? 0,
    timeout_secs: int(raw.timeout_secs) ?? 60,
  }
}

export interface LoadedAppConfig {
  config: AppConfig
  configDir: string
  configFile: string
  exists: boolean
}

/** Parse a Baton-shaped `config.toml` from the plugin config directory. */
export function loadAppConfig(configDirInput?: string): LoadedAppConfig {
  const configDir = resolveConfigDir(configDirInput)
  const configFile = join(configDir, 'config.toml')
  const exists = existsSync(configFile)
  const config = defaultAppConfig()
  let root: TomlObject = {}
  if (exists) {
    const text = readFileSync(configFile, 'utf8')
    root = parseToml(text)
  }

  const providers = obj(root.providers)
  for (const [name, value] of Object.entries(providers)) {
    const parsed = parseProvider(obj(value))
    if (!parsed.base_url) throw new Error(`providers.${name}.base_url 不能为空`)
    if (!/^https?:\/\//i.test(parsed.base_url)) {
      throw new Error(`providers.${name}.base_url 不是有效的 http/https URL`)
    }
    if (parsed.timeout_secs <= 0) throw new Error(`providers.${name}.timeout_secs 必须大于 0`)
    config.providers[name] = parsed
  }

  const models = obj(root.models)
  for (const [name, value] of Object.entries(models)) {
    const parsed = parseModel(obj(value))
    if (!parsed.provider) throw new Error(`models.${name}.provider 不能为空`)
    if (!parsed.model) throw new Error(`models.${name}.model 不能为空`)
    config.models[name] = parsed
  }

  const pools = obj(root.pools)
  for (const [name, value] of Object.entries(pools)) {
    const rawMembers = obj(value).members
    const members = Array.isArray(rawMembers)
      ? rawMembers
          .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
          .map(item => item.trim())
      : []
    config.pools[name] = { members } as PoolConfig
  }

  const roles = obj(root.roles)
  const roleConfig: RoleConfig = {}
  for (const role of ['workflow_main', 'exploration', 'dialogue_organizer', 'dialogue_reasoning', 'embedding'] as const) {
    const value = str(roles[role])
    if (value) roleConfig[role] = value
  }
  config.roles = roleConfig

  const fp = obj(root.fingerprint)
  const fingerprint = defaultFingerprintConfig()
  fingerprint.base_dir = configDir
  const rawMode = str(fp.mode)
  if (
    rawMode &&
    !['local', 'embedding', 'service', 'local_model', 'local-model', 'localmodel', 'unconfigured', 'none'].includes(
      rawMode.toLowerCase(),
    )
  ) {
    throw new Error(`fingerprint.mode 非法：${rawMode}`)
  }
  fingerprint.mode = parseMode(rawMode)
  if (fp.kb_path !== undefined) {
    const raw = str(fp.kb_path)
    if (raw) fingerprint.kb_path = resolveConfigPath(configDir, raw, raw)
  } else {
    // Default KB path is configDir/data/knowledge.jsonl; when missing, the
    // embedded 16-entry KB is used as fallback (see release.ts).
    fingerprint.kb_path = join(configDir, 'data', 'knowledge.jsonl')
  }
  if (fp.index_path !== undefined) {
    const raw = str(fp.index_path)
    if (raw) fingerprint.index_path = resolveConfigPath(configDir, raw, raw)
  }
  if (fp.base_url !== undefined) fingerprint.base_url = str(fp.base_url)
  if (fp.api_key !== undefined) fingerprint.api_key = str(fp.api_key)
  if (fp.api_key_env !== undefined) fingerprint.api_key_env = str(fp.api_key_env)
  if (fp.model !== undefined) fingerprint.model = str(fp.model)
  if (fp.min_score !== undefined) {
    const score = num(fp.min_score)
    if (score === undefined || score < 0 || score > 1) {
      throw new Error('fingerprint.min_score 必须在 0 到 1 之间')
    }
    fingerprint.min_score = score
  }
  if (fp.max_candidates !== undefined) {
    const max = int(fp.max_candidates)
    if (max === undefined || max <= 0) throw new Error('fingerprint.max_candidates 必须大于 0')
    fingerprint.max_candidates = max
  }
  if (fp.fusion !== undefined) {
    const b = bool(fp.fusion)
    if (b === undefined) throw new Error('fingerprint.fusion 必须是布尔值')
    fingerprint.fusion = b
  }
  if (fp.trap_supplement !== undefined) {
    const b = bool(fp.trap_supplement)
    if (b === undefined) throw new Error('fingerprint.trap_supplement 必须是布尔值')
    fingerprint.trap_supplement = b
  }
  if (fp.trap_timeout_ms !== undefined) {
    const ms = int(fp.trap_timeout_ms)
    if (ms === undefined || ms <= 0) throw new Error('fingerprint.trap_timeout_ms 必须大于 0')
    fingerprint.trap_timeout_ms = ms
  }
  if (fp.kb_share_allowed !== undefined) {
    const b = bool(fp.kb_share_allowed)
    if (b === undefined) throw new Error('fingerprint.kb_share_allowed 必须是布尔值')
    fingerprint.kb_share_allowed = b
  }
  if (fp.timeout_secs !== undefined) {
    const timeout = int(fp.timeout_secs)
    if (timeout === undefined || timeout <= 0) {
      throw new Error('fingerprint.timeout_secs 必须大于 0')
    }
    fingerprint.timeout_secs = timeout
  }
  config.fingerprint = fingerprint

  const dialogue = obj(root.dialogue)
  const dialogueConfig = defaultDialogueConfig()
  if (dialogue.timeout_secs !== undefined) {
    const timeout = int(dialogue.timeout_secs)
    if (timeout === undefined || timeout <= 0) throw new Error('dialogue.timeout_secs 必须大于 0')
    dialogueConfig.timeout_secs = timeout
  }
  // Direct legacy-style dialogue fields (extension over Baton TOML, useful in dsh config).
  dialogueConfig.base_url = str(dialogue.base_url)
  dialogueConfig.api_key = str(dialogue.api_key)
  dialogueConfig.api_key_env = str(dialogue.api_key_env)
  dialogueConfig.small_model = str(dialogue.small_model)
  dialogueConfig.reasoning_model = str(dialogue.reasoning_model)
  config.dialogue = dialogueConfig

  const searchRaw = obj(root.search)
  const searchConfig: SearchConfig = defaultSearchConfig()
  const rawProvider = searchRaw.provider
  if (rawProvider !== undefined && rawProvider !== null && typeof rawProvider !== 'string') {
    throw new Error('search.provider 必须是字符串')
  }
  if (typeof rawProvider === 'string' && rawProvider.trim()) {
    const parsed = parseSearchProvider(rawProvider)
    if (!parsed) throw new Error(`search.provider 非法：${rawProvider}`)
    searchConfig.provider = parsed
  }
  if (searchRaw.base_url !== undefined) searchConfig.base_url = str(searchRaw.base_url)
  if (searchRaw.api_key !== undefined) searchConfig.api_key = str(searchRaw.api_key)
  if (searchRaw.api_key_env !== undefined) searchConfig.api_key_env = str(searchRaw.api_key_env)
  if (searchRaw.timeout_secs !== undefined) {
    const timeout = int(searchRaw.timeout_secs)
    if (timeout === undefined || timeout <= 0) throw new Error('search.timeout_secs 必须大于 0')
    searchConfig.timeout_secs = timeout
  }
  if (searchRaw.max_results !== undefined) {
    const max = int(searchRaw.max_results)
    if (max === undefined || max < 0) throw new Error('search.max_results 必须是非负整数')
    searchConfig.max_results = max
  }
  if (searchRaw.count !== undefined) {
    const count = int(searchRaw.count)
    if (count === undefined || count < 0) throw new Error('search.count 必须是非负整数')
    searchConfig.count = count
  } else if (searchRaw.max_results !== undefined) {
    searchConfig.count = Math.min(50, Math.max(1, searchConfig.max_results))
  }
  if (searchRaw.need_content !== undefined) {
    const b = bool(searchRaw.need_content)
    if (b === undefined) throw new Error('search.need_content 必须是布尔值')
    searchConfig.need_content = b
  }
  if (searchRaw.rewrite_query !== undefined) {
    const b = bool(searchRaw.rewrite_query)
    if (b === undefined) throw new Error('search.rewrite_query 必须是布尔值')
    searchConfig.rewrite_query = b
  }
  if (searchRaw.event_terms !== undefined) {
    if (!Array.isArray(searchRaw.event_terms)) throw new Error('search.event_terms 必须是字符串数组')
    const terms: string[] = []
    for (const item of searchRaw.event_terms) {
      if (typeof item !== 'string') throw new Error('search.event_terms 必须是字符串数组')
      if (item.trim()) terms.push(item.trim())
    }
    searchConfig.event_terms = terms
  }
  if (searchRaw.ori_question !== undefined) searchConfig.ori_question = str(searchRaw.ori_question)
  if (searchRaw.localization !== undefined) searchConfig.localization = str(searchRaw.localization)
  config.search = searchConfig

  const serviceRaw = obj(root.embedding_service)
  const serviceDefaults = defaultEmbeddingServiceConfig()
  const rawExtra = serviceRaw.extra_args
  if (serviceRaw.extra_args !== undefined && !Array.isArray(rawExtra)) {
    throw new Error('embedding_service.extra_args 必须是字符串数组')
  }
  const rawPython = str(serviceRaw.python_path)
  const rawScript = str(serviceRaw.script_path)
  const serviceConfig = normalizeEmbeddingServiceConfig({
    enabled: bool(serviceRaw.enabled) ?? serviceDefaults.enabled,
    auto_start: bool(serviceRaw.auto_start) ?? serviceDefaults.auto_start,
    // Explicit paths resolve against the plugin config dir; env defaults stay as-is.
    python_path: rawPython ? resolveConfigPath(configDir, rawPython, rawPython) : undefined,
    script_path: rawScript ? resolveConfigPath(configDir, rawScript, rawScript) : undefined,
    host: str(serviceRaw.host),
    port: int(serviceRaw.port),
    extra_args: Array.isArray(rawExtra)
      ? rawExtra.filter((item): item is string => typeof item === 'string')
      : undefined,
    start_timeout_secs: int(serviceRaw.start_timeout_secs),
  })
  config.embedding_service = serviceConfig

  const guidanceRaw = obj(root.guidance)
  config.guidance = {
    enabled: bool(guidanceRaw.enabled) ?? true,
    extra: str(guidanceRaw.extra),
  }

  return { config, configDir, configFile, exists }
}

export function loadToolsConfigText(configDirInput?: string): { text: string; file: string; exists: boolean } {
  const configDir = resolveConfigDir(configDirInput)
  const file = join(configDir, 'tools.toml')
  if (!existsSync(file)) return { text: '', file, exists: false }
  return { text: readFileSync(file, 'utf8'), file, exists: true }
}
