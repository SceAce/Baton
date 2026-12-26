import { spawn } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import { basename } from 'node:path'
import { parseToml, type TomlObject } from './toml.ts'
import { loadToolsConfigText } from './config.ts'
import { charCount } from './util.ts'

export const BUILTIN_TOOL_NAMES = [
  'text_analysis',
  'inspect',
  'shell',
  'search',
  'fingerprint',
  'dialogue',
  'model_probe',
  'remote_probe',
  'read_evidence',
] as const

export const TOOL_ID_RE = /^[a-z][a-z0-9_-]{0,47}$/
const CLI_PATH_MAX_CHARS = 1024
const CLI_ARGS_MAX_CHARS = 4000
const CLI_PROMPT_USAGE_MAX_CHARS = 4000
const CLI_DESCRIPTION_MAX_CHARS = 1000
const CLI_TITLE_MAX_CHARS = 100
const CLI_TIMEOUT_DEFAULT_SECS = 60
const CLI_TIMEOUT_MIN_SECS = 1
const CLI_TIMEOUT_MAX_SECS = 600
const EXTRA_ARGS_MAX_TOKEN_CHARS = 128
const EXTRA_ARGS_MAX_CHARS = 400
/** Reject shell metacharacters, whitespace, quotes and control characters before any allowlist check. */
const EXTRA_ARGS_FORBIDDEN_RE = /[\s;|&$`<>()\\'"\x00-\x1f\x7f]/
const EXTENSION_LIST_RE = /^[A-Za-z0-9_.-]+(?:,[A-Za-z0-9_.-]+)*$/
const NUMBER_RANGE_LIST_RE = /^[0-9]+(?:-[0-9]+)?(?:,[0-9]+(?:-[0-9]+)?)*$/
const HTTP_STATUS_LIST_RE = /^[0-9]{3}(?:-[0-9]{3})?(?:,[0-9]{3}(?:-[0-9]{3})?)*$/

/** How an allowlisted extra flag consumes its value. */
export type ExtraArgValueMode = 'none' | 'required' | 'optional'

export interface ExtraArgFlagSpec {
  flag: string
  value: ExtraArgValueMode
  valuePattern?: RegExp
  valueHint?: string
}

export interface ExtraArgsProfile {
  /** Human-readable tool/profile name used in error messages. */
  tool: string
  flags: ExtraArgFlagSpec[]
  maxTokens: number
  maxChars: number
}

const EXT_HINT = '扩展名列表，如 .zip,.bak 或 zip,bak（仅字母/数字/下划线/点/连字符/逗号）'
const NUM_HINT = '数字或范围/列表，如 28、100-200、10,20'
const STATUS_HINT = 'HTTP 状态码或范围/列表，如 404、403,404、500-599'

/**
 * Strict per-tool allowlist for `baton_tool_run` `input.extra_args`.
 *
 * Only Web fuzz tools are opened up. ffuf's `-x` is a proxy flag (not an
 * extension flag), so it is intentionally NOT allowlisted; use `-e` for
 * extensions. Flags not listed here must be passed via DSH `bash` instead.
 */
export const EXTRA_ARGS_PROFILES: Readonly<Record<string, ExtraArgsProfile>> = {
  ffuf: {
    tool: 'ffuf',
    flags: [
      { flag: '-ac', value: 'none' },
      { flag: '-e', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '-fs', value: 'required', valuePattern: NUMBER_RANGE_LIST_RE, valueHint: `响应大小过滤；${NUM_HINT}` },
      { flag: '-fl', value: 'required', valuePattern: NUMBER_RANGE_LIST_RE, valueHint: `响应行数过滤；${NUM_HINT}` },
      { flag: '-fw', value: 'required', valuePattern: NUMBER_RANGE_LIST_RE, valueHint: `响应词数过滤；${NUM_HINT}` },
      { flag: '-fc', value: 'required', valuePattern: HTTP_STATUS_LIST_RE, valueHint: `响应状态码过滤；${STATUS_HINT}` },
    ],
    maxTokens: 24,
    maxChars: EXTRA_ARGS_MAX_CHARS,
  },
  gobuster: {
    tool: 'gobuster',
    flags: [
      { flag: '--exclude-length', value: 'required', valuePattern: NUMBER_RANGE_LIST_RE, valueHint: `排除的响应长度；${NUM_HINT}` },
      { flag: '--xl', value: 'required', valuePattern: NUMBER_RANGE_LIST_RE, valueHint: `--exclude-length 的别名；${NUM_HINT}` },
      { flag: '-x', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '--extensions', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '--force', value: 'none' },
    ],
    maxTokens: 24,
    maxChars: EXTRA_ARGS_MAX_CHARS,
  },
  dirsearch: {
    tool: 'dirsearch',
    flags: [
      { flag: '-e', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '--extensions', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '-f', value: 'none' },
      { flag: '--force-extensions', value: 'none' },
      { flag: '-x', value: 'required', valuePattern: HTTP_STATUS_LIST_RE, valueHint: `排除状态码；${STATUS_HINT}` },
      { flag: '--exclude-status', value: 'required', valuePattern: HTTP_STATUS_LIST_RE, valueHint: `排除状态码；${STATUS_HINT}` },
    ],
    maxTokens: 24,
    maxChars: EXTRA_ARGS_MAX_CHARS,
  },
  feroxbuster: {
    tool: 'feroxbuster',
    flags: [
      { flag: '-x', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '--extensions', value: 'required', valuePattern: EXTENSION_LIST_RE, valueHint: EXT_HINT },
      { flag: '-B', value: 'optional', valuePattern: EXTENSION_LIST_RE, valueHint: `可选备份扩展名列表；${EXT_HINT}` },
      { flag: '--collect-backups', value: 'optional', valuePattern: EXTENSION_LIST_RE, valueHint: `可选备份扩展名列表；${EXT_HINT}` },
      { flag: '-C', value: 'required', valuePattern: HTTP_STATUS_LIST_RE, valueHint: `过滤状态码；${STATUS_HINT}` },
      { flag: '--filter-status', value: 'required', valuePattern: HTTP_STATUS_LIST_RE, valueHint: `过滤状态码；${STATUS_HINT}` },
    ],
    maxTokens: 24,
    maxChars: EXTRA_ARGS_MAX_CHARS,
  },
}

export const EXTRA_ARGS_TOOL_NAMES: readonly string[] = Object.keys(EXTRA_ARGS_PROFILES)

export interface CliToolConfig {
  title: string
  description: string
  scope: string
  path: string
  args_template: string
  prompt_usage?: string
  timeout_secs: number
  requires_materials: boolean
  use_sudo: boolean
  ssh_host?: string
  enabled: boolean
  tags: string[]
}

export interface ToolSpec {
  kind: string
  name: string
  title: string
  description: string
  prompt_usage: string
  input_schema: Record<string, unknown>
  requires_materials: boolean
  network: 'local' | 'external'
  side_effects: string[]
  default_timeout_secs?: number
  source: 'builtin' | 'cli'
  scope: 'local'
  enabled: boolean
  command_template?: string
  timeout_secs?: number
  fields: string[]
  cli?: CliToolConfig
}

export interface ToolLayerConfig {
  settings: { disabled_builtins: string[]; disabled_mcp_tools: string[] }
  cli_tools: Record<string, CliToolConfig>
}

export interface ToolView extends Omit<ToolSpec, 'input_schema' | 'cli' | 'command_template'> {
  command_template?: string
  available: boolean
  unavailable_reason?: string
  /** How this entry is invoked: configured local CLIs go through baton_tool_run; builtins use native Baton tools. */
  call_via: 'baton_tool_run' | 'native'
  /**
   * In a DSH session no Baton material upload is needed for CLI tools: pass
   * absolute paths in `input` directly. Kept explicit because `requires_materials`
   * describes the original Baton app semantics, not DSH usage.
   */
  material_upload_required: boolean
}

export function defaultCliConfig(): CliToolConfig {
  return {
    title: '',
    description: '',
    scope: 'local',
    path: '',
    args_template: '',
    timeout_secs: CLI_TIMEOUT_DEFAULT_SECS,
    requires_materials: true,
    use_sudo: false,
    enabled: true,
    tags: [],
  }
}

export function defaultToolLayer(): ToolLayerConfig {
  return {
    settings: { disabled_builtins: [], disabled_mcp_tools: [] },
    cli_tools: {},
  }
}

export function isValidToolId(name: string): boolean {
  return TOOL_ID_RE.test(name)
}

function isBuiltinToolName(name: string): boolean {
  return (BUILTIN_TOOL_NAMES as readonly string[]).includes(name)
}

function isValidPlaceholderName(name: string): boolean {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(name)
}

export function escapeShellArg(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`
}

export function parseCommandTemplate(template: string): string[] {
  const fields: string[] = []
  let i = 0
  while (i < template.length) {
    const ch = template[i]
    if (ch === '{') {
      let inner = ''
      let closed = false
      i += 1
      while (i < template.length) {
        const next = template[i]
        if (next === '}') {
          closed = true
          i += 1
          break
        }
        if (next === '{') throw new Error('命令模板不支持嵌套花括号')
        inner += next
        i += 1
      }
      if (!closed) throw new Error('命令模板包含未闭合的花括号')
      if (!inner) throw new Error('命令模板包含空占位符 {}')
      if (!isValidPlaceholderName(inner)) {
        throw new Error(`命令模板占位符非法：{${inner}}（字段名需匹配 [A-Za-z_][A-Za-z0-9_]*）`)
      }
      if (inner === '_tool') throw new Error('命令模板占位符不能使用保留字段名 _tool')
      if (!fields.includes(inner)) fields.push(inner)
    } else if (ch === '}') {
      throw new Error('命令模板包含未配对的右花括号')
    } else {
      i += 1
    }
  }
  return fields
}

export function renderCommandTemplate(template: string, input: Record<string, unknown>): string {
  let out = ''
  let i = 0
  while (i < template.length) {
    const ch = template[i]
    if (ch === '{') {
      let inner = ''
      let closed = false
      i += 1
      while (i < template.length) {
        const next = template[i]
        if (next === '}') {
          closed = true
          i += 1
          break
        }
        if (next === '{') throw new Error('命令模板不支持嵌套花括号')
        inner += next
        i += 1
      }
      if (!closed) throw new Error('命令模板包含未闭合的花括号')
      if (!inner) throw new Error('命令模板包含空占位符 {}')
      if (!isValidPlaceholderName(inner)) throw new Error(`命令模板占位符非法：{${inner}}`)
      if (inner === '_tool') throw new Error('命令模板占位符不能使用保留字段名 _tool')
      const value = input[inner]
      if (typeof value !== 'string') {
        if (value === undefined || value === null) throw new Error(`缺少必填字段：input.${inner}`)
        // Numeric/boolean tool parameters (e.g. strings min_len=5) are common;
        // accept finite numbers and booleans and stringify them for the shell.
        if (typeof value === 'number' && Number.isFinite(value)) {
          out += escapeShellArg(String(value))
          continue
        }
        if (typeof value === 'boolean') {
          out += escapeShellArg(String(value))
          continue
        }
        throw new Error(`input.${inner} 必须是字符串（数字/布尔会自动转字符串）`)
      }
      if (!value.trim()) throw new Error(`input.${inner} 不能为空字符串`)
      out += escapeShellArg(value)
    } else if (ch === '}') {
      throw new Error('命令模板包含未配对的右花括号')
    } else {
      out += ch
      i += 1
    }
  }
  return out
}

export function autoPromptUsage(fields: string[], description: string): string {
  const obj = `{${fields.map(field => `"${field}":"..."`).join(',')}}`
  return `${obj}；${description.trim()}`
}

/** Resolve the extra_args allowlist profile by tool name or executable basename. */
export function extraArgsProfileFor(toolName: string, toolPath?: string): ExtraArgsProfile | undefined {
  const candidates: string[] = [toolName.trim().toLowerCase()]
  if (toolPath) {
    const base = basename(toolPath.trim()).toLowerCase()
    candidates.push(base, base.replace(/\.(py|sh)$/, ''))
  }
  for (const candidate of candidates) {
    if (candidate && Object.prototype.hasOwnProperty.call(EXTRA_ARGS_PROFILES, candidate)) {
      return EXTRA_ARGS_PROFILES[candidate]
    }
  }
  return undefined
}

function extraArgsProfileForSpec(spec: ToolSpec): ExtraArgsProfile | undefined {
  // If a template itself declares `{extra_args}`, treat it as a normal field.
  if (spec.fields.includes('extra_args')) return undefined
  return extraArgsProfileFor(spec.name, spec.cli?.path)
}

function allowedExtraFlagsHint(profile: ExtraArgsProfile): string {
  return profile.flags
    .map(flag => {
      if (flag.value === 'none') return flag.flag
      if (flag.value === 'optional') return `${flag.flag}[=值]`
      return `${flag.flag} <值>`
    })
    .join('、')
}

export function buildCustomToolInputSchema(
  fields: string[],
  extraArgsProfile?: ExtraArgsProfile,
  toolName?: string,
): Record<string, unknown> {
  // `ida_headless` is a multi-action tool: info/funcs/strings/imports/exports
  // do not need a target, and `format` has a wrapper default. Requiring both
  // in the JSON schema made subagents abandon IDA after a validation error
  // even though `--target`/`--format` are optional in the wrapper.
  const ida = toolName === 'ida_headless'
  const properties: Record<string, unknown> = {}
  for (const field of fields) {
    let description = `必填参数 ${field}`
    if (ida && field === 'action') {
      description = '操作：info / funcs / decompile / disasm / strings / imports / exports / xrefs'
    } else if (ida && field === 'target') {
      description = 'decompile/disasm/xrefs 必填（函数名或 0x 地址）；info/funcs/strings/imports/exports 可省略或填 -'
    } else if (ida && field === 'format') {
      description = '输出格式：json（默认）或 text；可省略'
    }
    properties[field] = {
      type: 'string',
      minLength: 1,
      description,
    }
  }
  if (extraArgsProfile && !fields.includes('extra_args')) {
    properties.extra_args = {
      type: 'array',
      maxItems: extraArgsProfile.maxTokens,
      items: { type: 'string', minLength: 1, maxLength: EXTRA_ARGS_MAX_TOKEN_CHARS },
      description:
        `可选受控额外参数（仅 ${extraArgsProfile.tool} 白名单）：${allowedExtraFlagsHint(extraArgsProfile)}。` +
        '每个 flag 及其值各占一项；未知 flag、孤立位置参数、含空白/分号/$/反引号/管道/重定向/引号/换行的值会被拒绝。' +
        '白名单外参数请改用 bash 并保留原始输出。示例见 prompt_usage。',
    }
  }
  const required = ida
    ? fields.filter(field => field !== 'target' && field !== 'format')
    : [...fields]
  return { type: 'object', required, properties }
}

export function validateCliConfig(name: string, cfg: CliToolConfig): void {
  if (!isValidToolId(name)) {
    throw new Error(
      `工具名称非法：必须匹配 ^[a-z][a-z0-9_-]{0,47}$（小写字母开头，可含数字、下划线、连字符，最多 48 字符）`,
    )
  }
  if (isBuiltinToolName(name)) throw new Error(`工具名称不能与内置工具重名：${name}`)
  if (name.startsWith('mcp__')) throw new Error('CLI 工具名称不能使用保留前缀 mcp__')
  const title = cfg.title.trim()
  if (!title) throw new Error('工具标题不能为空')
  if (charCount(title) > CLI_TITLE_MAX_CHARS) throw new Error(`工具标题过长：最多 ${CLI_TITLE_MAX_CHARS} 个字符`)
  const description = cfg.description.trim()
  if (!description) throw new Error('工具描述不能为空')
  if (charCount(description) > CLI_DESCRIPTION_MAX_CHARS) {
    throw new Error(`工具描述过长：最多 ${CLI_DESCRIPTION_MAX_CHARS} 个字符`)
  }
  const path = cfg.path.trim()
  if (!path) throw new Error('工具路径不能为空')
  if (charCount(path) > CLI_PATH_MAX_CHARS) throw new Error(`工具路径过长：最多 ${CLI_PATH_MAX_CHARS} 个字符`)
  if (/[\0\n\r]/.test(path)) throw new Error('工具路径不能包含控制字符')
  if (charCount(cfg.args_template) > CLI_ARGS_MAX_CHARS) {
    throw new Error(`参数模板过长：最多 ${CLI_ARGS_MAX_CHARS} 个字符`)
  }
  parseCommandTemplate(cfg.args_template)
  if (cfg.prompt_usage && charCount(cfg.prompt_usage.trim()) > CLI_PROMPT_USAGE_MAX_CHARS) {
    throw new Error(`prompt_usage 过长：最多 ${CLI_PROMPT_USAGE_MAX_CHARS} 个字符`)
  }
  if (
    !Number.isInteger(cfg.timeout_secs) ||
    cfg.timeout_secs < CLI_TIMEOUT_MIN_SECS ||
    cfg.timeout_secs > CLI_TIMEOUT_MAX_SECS
  ) {
    throw new Error(
      `timeout_secs 必须在 ${CLI_TIMEOUT_MIN_SECS} 到 ${CLI_TIMEOUT_MAX_SECS} 之间`,
    )
  }
  if (cfg.tags.length > 20) throw new Error('tags 最多允许 20 个')
  for (const tag of cfg.tags) {
    const trimmed = tag.trim()
    if (!trimmed) throw new Error('tags 不能包含空字符串')
    if (charCount(trimmed) > 50) throw new Error(`tag 过长：${trimmed}`)
  }
  const scope = cfg.scope.trim().toLowerCase()
  if (scope !== 'local') {
    throw new Error(`仅支持本地工具（scope=local），不支持 scopes：${cfg.scope}`)
  }
}

export function normalizeCliConfig(cfg: CliToolConfig): CliToolConfig {
  return {
    ...cfg,
    scope: cfg.scope.trim().toLowerCase(),
    title: cfg.title.trim(),
    description: cfg.description.trim(),
    path: cfg.path.trim(),
    args_template: cfg.args_template.trim(),
    prompt_usage: cfg.prompt_usage?.trim() || undefined,
    ssh_host: undefined,
    tags: [...new Set(cfg.tags.map(tag => tag.trim()).filter(Boolean))],
  }
}

function obj(value: unknown): TomlObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as TomlObject)
    : {}
}

function str(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined
}

function int(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isInteger(value) ? value : undefined
}

function bool(value: unknown): boolean | undefined {
  return typeof value === 'boolean' ? value : undefined
}

function parseCliTool(raw: TomlObject): CliToolConfig {
  const defaults = defaultCliConfig()
  return {
    title: str(raw.title) ?? defaults.title,
    description: str(raw.description) ?? defaults.description,
    scope: str(raw.scope) ?? defaults.scope,
    path: str(raw.path) ?? defaults.path,
    args_template: str(raw.args_template) ?? defaults.args_template,
    prompt_usage: str(raw.prompt_usage),
    timeout_secs: int(raw.timeout_secs) ?? defaults.timeout_secs,
    requires_materials: bool(raw.requires_materials) ?? defaults.requires_materials,
    use_sudo: bool(raw.use_sudo) ?? defaults.use_sudo,
    ssh_host: str(raw.ssh_host),
    enabled: bool(raw.enabled) ?? defaults.enabled,
    tags: Array.isArray(raw.tags)
      ? raw.tags.filter((item): item is string => typeof item === 'string')
      : [],
  }
}

export interface ParsedToolLayer {
  layer: ToolLayerConfig
  warnings: string[]
}

export function parseToolLayerText(text: string): ParsedToolLayer {
  const warnings: string[] = []
  const layer = defaultToolLayer()
  if (!text.trim()) return { layer, warnings }
  let root: TomlObject
  try {
    root = parseToml(text)
  } catch (error) {
    warnings.push(`tools.toml 格式错误，使用默认工具配置：${(error as Error).message}`)
    return { layer, warnings }
  }
  const settings = obj(root.settings)
  if (Array.isArray(settings.disabled_builtins)) {
    layer.settings.disabled_builtins = settings.disabled_builtins.filter(
      (item): item is string => typeof item === 'string',
    )
  }
  if (Array.isArray(settings.disabled_mcp_tools)) {
    layer.settings.disabled_mcp_tools = settings.disabled_mcp_tools.filter(
      (item): item is string => typeof item === 'string',
    )
  }
  const cliTools = obj(root.cli_tools)
  for (const [name, value] of Object.entries(cliTools)) {
    const cfg = normalizeCliConfig(parseCliTool(obj(value)))
    try {
      validateCliConfig(name, cfg)
      layer.cli_tools[name] = cfg
    } catch (error) {
      warnings.push(`跳过非法工具配置 ${name}：${(error as Error).message}`)
    }
  }
  if (Object.keys(obj(root.mcp_servers)).length > 0) {
    warnings.push('mcp_servers 配置已忽略（本插件只移植本地工具层，不移植 MCP/SSH）')
  }
  return { layer, warnings }
}

function builtinTool(
  kind: string,
  name: string,
  title: string,
  description: string,
  promptUsage: string,
  inputSchema: Record<string, unknown>,
  requiresMaterials: boolean,
  network: 'local' | 'external',
  sideEffects: string[],
  timeoutSecs?: number,
): ToolSpec {
  return {
    kind,
    name,
    title,
    description,
    prompt_usage: promptUsage,
    input_schema: inputSchema,
    requires_materials: requiresMaterials,
    network,
    side_effects: sideEffects,
    default_timeout_secs: timeoutSecs,
    source: 'builtin',
    scope: 'local',
    enabled: true,
    timeout_secs: timeoutSecs,
    fields: [],
  }
}

export function builtinSpecs(): ToolSpec[] {
  return [
    builtinTool(
      'text_analysis',
      'text_analysis',
      '文本分析',
      '统计工作区文本文件的行数、词频或不同内容。',
      '{"mode":"lines"|"token_frequencies"|"distinct","material_id":"可选材料ID","filename":"可选文件名"}；统计文本的行数、词频或不同内容。',
      {
        type: 'object',
        required: ['mode'],
        properties: {
          mode: {
            type: 'string',
            enum: ['lines', 'token_frequencies', 'distinct'],
            description: '分析模式',
          },
          material_id: { type: 'string', description: '可选材料 ID' },
          filename: { type: 'string', description: '可选文件名' },
        },
      },
      true,
      'local',
      ['读取工作区内的文本材料副本，不修改原件'],
    ),
    builtinTool(
      'inspect',
      'inspect',
      '检查分析',
      '检查附件元数据、结构、可打印字符串与 Probe 结果。',
      '{} 或 {"material_ids":["材料ID"]}；检查附件元数据与结构。',
      {
        type: 'object',
        properties: {
          material_ids: {
            type: 'array',
            items: { type: 'string' },
            description: '可选材料 ID 列表；省略时检查本次尝试使用的全部材料',
          },
        },
      },
      true,
      'local',
      ['读取工作区材料副本与只读原件'],
    ),
    builtinTool(
      'shell',
      'shell',
      '命令执行',
      '在独立尝试工作区中运行 shell 命令（本地进程，非 OS 沙箱）。',
      '{"command":"...","timeout_secs":可选整数}；在隔离副本中执行命令；工作区根目录已包含题目材料副本，直接使用相对文件名，不要用 find / 全盘搜索宿主。仅用于明确必要的分析命令，不要尝试访问宿主原始文件、其他题目目录或外部凭据。',
      {
        type: 'object',
        required: ['command'],
        properties: {
          command: { type: 'string', description: '要执行的 shell 命令（UTF-8）' },
          timeout_secs: {
            type: 'number',
            minimum: 0,
            description: '可选超时秒数（运行时上限 600 秒）',
          },
        },
      },
      true,
      'local',
      ['在尝试工作区副本中启动本机 shell 进程', '可读写工作区文件并访问本机网络（非 OS 级沙箱）'],
      600,
    ),
    builtinTool(
      'search',
      'search',
      '公开搜索',
      '查询公开搜索服务，返回相关摘要与原始来源链接并合并重复来源。',
      '{"query":"..."}；公开搜索。只提供必要且可公开的查询词，不含私有信息、候选或未授权附件内容。',
      {
        type: 'object',
        properties: {
          query: {
            type: 'string',
            description: '可公开搜索的查询词；为空时由低成本探索角色或题目目标生成',
          },
        },
      },
      false,
      'external',
      ['向已配置的公开搜索服务发送脱敏查询', '可能按服务约定产生调用费用'],
    ),
    builtinTool(
      'fingerprint',
      'fingerprint',
      '指纹匹配',
      '使用本地知识库/嵌入模型匹配材料指纹，返回相似知识条目与来源。',
      '{"material_id":"可选材料ID","filename":"可选文件名","query":"可选文本描述"}；本地知识库指纹匹配（query 直接检索文本描述，如技术假设或线索）。',
      {
        type: 'object',
        properties: {
          material_id: { type: 'string', description: '可选材料 ID' },
          filename: { type: 'string', description: '可选文件名' },
          query: {
            type: 'string',
            minLength: 1,
            description: '可选自由文本描述/假设，用于直接检索知识库',
          },
        },
      },
      true,
      'external',
      ['可能向已配置的嵌入服务发送脱敏后的指纹文本（local 模式不发请求）'],
    ),
    builtinTool(
      'dialogue',
      'dialogue',
      '对话建议',
      '先整理可分享背景，再向推理模型咨询建议与依据；建议不会自动写入事实。',
      '{"question":"..."}；向对话层咨询建议。建议不是事实，不能直接写入 facts，也不能借此规避任务规则。',
      {
        type: 'object',
        properties: {
          question: { type: 'string', description: '可选问题；为空时使用题目目标' },
        },
      },
      true,
      'external',
      ['向已配置的对话模型发送脱敏后的目标、事实、材料元数据与已授权摘录'],
    ),
    builtinTool(
      'model_probe',
      'model_probe',
      '模型 Probe 分析',
      '用 Probe 模型只读分析材料元数据/允许分享的摘录，返回摘要、观察与知识检索查询。',
      '{"material_id":"可选材料ID","filename":"可选文件名","focus":"可选关注点"}；让 Probe 模型分析材料，输出只作参考。',
      {
        type: 'object',
        properties: {
          material_id: { type: 'string', description: '可选材料 ID' },
          filename: { type: 'string', description: '可选文件名' },
          focus: { type: 'string', description: '可选关注点' },
        },
      },
      true,
      'external',
      ['向已配置的 Probe 模型发送脱敏后的目标、材料元数据与允许分享的摘录'],
    ),
    builtinTool(
      'remote_probe',
      'remote_probe',
      '远程探测',
      '对题目提供的远程 HTTP/TCP 目标做有界探测（单目标、单请求），可选用 Probe 模型分析响应。',
      '{"target":"URL 或 host:port","mode":"http|banner","method":"GET|HEAD","path":"/","focus":"可选关注点","analyze":true}；只探测用户明确提供的单一目标，不扫描网段。',
      {
        type: 'object',
        required: ['target'],
        properties: {
          target: { type: 'string', description: 'URL（http/https）或 host:port' },
          mode: { type: 'string', enum: ['http', 'banner'], description: '探测模式，默认 http' },
          method: { type: 'string', enum: ['GET', 'HEAD'], description: 'HTTP 方法，默认 GET' },
          path: { type: 'string', description: 'HTTP 路径，默认 /' },
          focus: { type: 'string', description: '可选 Probe 模型分析关注点' },
          analyze: {
            type: 'boolean',
            description: '是否用 Probe 模型分析响应，默认 true（Probe 启用时）',
          },
        },
      },
      false,
      'external',
      [
        '向指定目标发起一次有界 HTTP/TCP 探测（不跟随重定向、不扫描网段）',
        '可能调用 Probe 模型分析脱敏后的响应摘要，产生外部调用费用',
      ],
    ),
    builtinTool(
      'read_evidence',
      'read_evidence',
      '读取背景证据',
      '按稳定 ID 只读读取报告、任务日志、快照文件或任务台账，避免重新执行任务获取背景。',
      '{"kind":"report|task_log|snapshot_file|task_ledger","id":"报告/任务/快照ID","path":"快照内文件路径","offset":"可选起始行号（0 起）","max_chars":4000}；只读读取已有背景证据；长日志用 offset 分段读取，不要反复派发 shell 截取。',
      {
        type: 'object',
        required: ['kind'],
        properties: {
          kind: {
            type: 'string',
            enum: ['report', 'task_log', 'snapshot_file', 'task_ledger'],
          },
          id: { type: 'string', description: 'report/task_log 使用 report_id；snapshot_file 使用 snapshot_id' },
          path: { type: 'string', description: 'snapshot_file 的快照内相对路径' },
          offset: { type: 'number', minimum: 0, description: '可选起始行号（0 起），用于分段读取任务日志/快照文本' },
          max_chars: {
            type: 'number',
            minimum: 200,
            maximum: 20000,
            description: '返回文本上限，默认 4000',
          },
        },
      },
      false,
      'local',
      ['只读读取本题目已保存的报告、日志、快照文件与任务台账'],
    ),
  ]
}

function compileCliSpec(name: string, cfg: CliToolConfig): ToolSpec {
  validateCliConfig(name, cfg)
  const fields = parseCommandTemplate(cfg.args_template)
  const description = cfg.description.trim()
  const promptUsage = cfg.prompt_usage?.trim() || autoPromptUsage(fields, description)
  const extraArgsProfile = fields.includes('extra_args')
    ? undefined
    : extraArgsProfileFor(name, cfg.path)
  return {
    kind: 'custom',
    name,
    title: cfg.title.trim(),
    description,
    prompt_usage: promptUsage,
    input_schema: buildCustomToolInputSchema(fields, extraArgsProfile, name),
    requires_materials: cfg.requires_materials,
    network: 'local',
    side_effects: ['在本地工作区执行 CLI 工具（非 OS 级沙箱）'],
    default_timeout_secs: cfg.timeout_secs,
    source: 'cli',
    scope: 'local',
    enabled: cfg.enabled,
    command_template: cfg.args_template.trim()
      ? `${cfg.path.trim()} ${cfg.args_template.trim()}`
      : cfg.path.trim(),
    timeout_secs: cfg.timeout_secs,
    fields,
    cli: cfg,
  }
}

/**
 * Validate and flatten `input.extra_args` against the tool's allowlist.
 * Returns shell-safe tokens in the original flag/value order. The caller is
 * still responsible for POSIX shell escaping when rendering the command.
 */
export function validateExtraArgs(spec: ToolSpec, input: unknown): string[] {
  const record =
    typeof input === 'object' && input !== null && !Array.isArray(input)
      ? (input as Record<string, unknown>)
      : {}
  const raw = record.extra_args
  const profile = extraArgsProfileForSpec(spec)
  if (!profile) {
    if (raw !== undefined && raw !== null) {
      throw new Error(
        `工具 ${spec.name} 不支持 extra_args：仅 ${EXTRA_ARGS_TOOL_NAMES.join('、')} 开放受控 extra_args；其他工具请使用模板字段或 DSH bash`,
      )
    }
    return []
  }
  if (raw === undefined || raw === null) return []
  if (!Array.isArray(raw)) {
    throw new Error('input.extra_args 必须是字符串数组（如 ["-ac","-e",".zip,.bak"]）')
  }
  if (raw.length > profile.maxTokens) {
    throw new Error(`input.extra_args 最多允许 ${profile.maxTokens} 项，实际 ${raw.length} 项`)
  }
  const tokens: string[] = []
  let totalChars = 0
  for (let index = 0; index < raw.length; index += 1) {
    const item = raw[index]
    const position = index + 1
    if (typeof item !== 'string') {
      throw new Error(`input.extra_args 第 ${position} 项必须是字符串`)
    }
    if (!item.trim()) throw new Error(`input.extra_args 第 ${position} 项不能为空字符串`)
    if (item.length > EXTRA_ARGS_MAX_TOKEN_CHARS) {
      throw new Error(
        `input.extra_args 第 ${position} 项过长：最多 ${EXTRA_ARGS_MAX_TOKEN_CHARS} 个字符，实际 ${item.length} 个`,
      )
    }
    if (EXTRA_ARGS_FORBIDDEN_RE.test(item)) {
      throw new Error(
        `input.extra_args 第 ${position} 项包含不允许的字符（空白、分号、$、反引号、管道、重定向、引号、括号、反斜杠或换行等）：${JSON.stringify(item)}`,
      )
    }
    totalChars += item.length
    tokens.push(item)
  }
  if (totalChars > profile.maxChars) {
    throw new Error(
      `input.extra_args 总长度过长：最多 ${profile.maxChars} 个字符，实际 ${totalChars} 个`,
    )
  }
  const validateValue = (flagSpec: ExtraArgFlagSpec, value: string, position: number): void => {
    if (!value) {
      throw new Error(`input.extra_args 第 ${position} 项：${flagSpec.flag} 缺少值（需要${flagSpec.valueHint ?? '受控值'}）`)
    }
    if (value.length > EXTRA_ARGS_MAX_TOKEN_CHARS) {
      throw new Error(
        `input.extra_args 第 ${position} 项：${flagSpec.flag} 的值过长（最多 ${EXTRA_ARGS_MAX_TOKEN_CHARS} 个字符）`,
      )
    }
    if (EXTRA_ARGS_FORBIDDEN_RE.test(value)) {
      throw new Error(
        `input.extra_args 第 ${position} 项：${flagSpec.flag} 的值包含不允许的字符：${JSON.stringify(value)}`,
      )
    }
    if (!flagSpec.valuePattern || !flagSpec.valuePattern.test(value)) {
      throw new Error(
        `input.extra_args 第 ${position} 项：${flagSpec.flag} 的值格式非法（需要${flagSpec.valueHint ?? '受控格式'}）：${JSON.stringify(value)}`,
      )
    }
  }
  const out: string[] = []
  let cursor = 0
  while (cursor < tokens.length) {
    const token = tokens[cursor] as string
    if (!token.startsWith('-')) {
      throw new Error(
        `input.extra_args 第 ${cursor + 1} 项必须是白名单 flag 引导的值，不能是孤立的位置参数：${JSON.stringify(token)}；允许：${allowedExtraFlagsHint(profile)}`,
      )
    }
    let flag = token
    let inlineValue: string | undefined
    // Long flags may use the `--flag=value` form; short flags must be separate tokens.
    if (token.startsWith('--')) {
      const eq = token.indexOf('=')
      if (eq >= 0) {
        flag = token.slice(0, eq)
        inlineValue = token.slice(eq + 1)
      }
    }
    const flagSpec = profile.flags.find(spec => spec.flag === flag)
    if (!flagSpec) {
      throw new Error(
        `input.extra_args 第 ${cursor + 1} 项：工具 ${spec.name} 不支持 flag ${JSON.stringify(flag)}（白名单：${allowedExtraFlagsHint(profile)}）`,
      )
    }
    if (inlineValue !== undefined) {
      if (flagSpec.value === 'none') {
        throw new Error(`input.extra_args 第 ${cursor + 1} 项：${flag} 不接受值`)
      }
      validateValue(flagSpec, inlineValue, cursor + 1)
      out.push(token)
      cursor += 1
      continue
    }
    if (flagSpec.value === 'none') {
      out.push(flag)
      cursor += 1
      continue
    }
    const next = tokens[cursor + 1]
    const hasSeparateValue = next !== undefined && !next.startsWith('-')
    if (flagSpec.value === 'required') {
      if (!hasSeparateValue) {
        const exampleValue =
          flagSpec.valuePattern === EXTENSION_LIST_RE
            ? '.zip,.bak'
            : flagSpec.valuePattern === HTTP_STATUS_LIST_RE
              ? '404'
              : '28'
        throw new Error(
          `input.extra_args 第 ${cursor + 1} 项：${flag} 需要一个值（需要${flagSpec.valueHint ?? '受控值'}；示例：["${flag}","${exampleValue}"]）`,
        )
      }
      validateValue(flagSpec, next as string, cursor + 2)
      out.push(flag, next as string)
      cursor += 2
      continue
    }
    // optional value
    if (hasSeparateValue) {
      validateValue(flagSpec, next as string, cursor + 2)
      out.push(flag, next as string)
      cursor += 2
    } else {
      out.push(flag)
      cursor += 1
    }
  }
  return out
}

/** Actions of `ida_headless` that do not need a target/format argument. */
const IDA_HEADLESS_ACTIONS = new Set([
  'info', 'funcs', 'decompile', 'disasm', 'strings', 'imports', 'exports', 'xrefs',
])
const IDA_TARGET_OPTIONAL_ACTIONS = new Set(['info', 'funcs', 'strings', 'imports', 'exports'])
const IDA_TARGET_REQUIRED_ACTIONS = new Set(['decompile', 'disasm', 'xrefs'])

/**
 * Fill wrapper-level defaults for `ida_headless` before validation/rendering.
 * `info/funcs/strings/imports/exports` accept an omitted target (`-`) and
 * `format` defaults to `json`; decompile/disasm/xrefs still require a target.
 * A general default-field mechanism would be nicer, but keeping this local
 * avoids changing the TOML/catalog schema shared with the Rust Baton app.
 */
export function normalizeCustomToolInput(
  spec: ToolSpec,
  input: unknown,
): Record<string, unknown> {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    return input as Record<string, unknown>
  }
  const record = input as Record<string, unknown>
  if (spec.name !== 'ida_headless') return record
  const normalized: Record<string, unknown> = { ...record }
  const action = typeof normalized.action === 'string' ? normalized.action.trim() : ''
  if (IDA_TARGET_OPTIONAL_ACTIONS.has(action)) {
    const target = normalized.target
    if (target === undefined || target === null || (typeof target === 'string' && !target.trim())) {
      normalized.target = '-'
    }
  }
  if (
    normalized.format === undefined ||
    normalized.format === null ||
    (typeof normalized.format === 'string' && !normalized.format.trim())
  ) {
    normalized.format = 'json'
  }
  return normalized
}

export function validateCustomToolInput(spec: ToolSpec, input: unknown): void {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    throw new Error('input 必须是 JSON 对象')
  }
  const record = normalizeCustomToolInput(spec, input)
  const extraArgsProfile = extraArgsProfileForSpec(spec)
  if (record._tool !== undefined) {
    if (typeof record._tool !== 'string') throw new Error('input._tool 必须是非空字符串')
    if (record._tool.trim() !== spec.name) {
      throw new Error(`input._tool 必须与工具名称一致：${spec.name}`)
    }
  }
  for (const key of Object.keys(record)) {
    if (key === '_tool') continue
    if (key === 'extra_args' && !spec.fields.includes('extra_args')) {
      if (!extraArgsProfile) {
        throw new Error(
          `工具 ${spec.name} 不支持 extra_args：仅 ${EXTRA_ARGS_TOOL_NAMES.join('、')} 开放受控 extra_args；其他工具请使用模板字段或 DSH bash`,
        )
      }
      continue
    }
    if (!spec.fields.includes(key)) throw new Error(`input 包含未知字段：${key}`)
  }
  if (spec.name === 'ida_headless') {
    const action = typeof record.action === 'string' ? record.action.trim() : ''
    if (action && !IDA_HEADLESS_ACTIONS.has(action)) {
      throw new Error(
        `ida_headless 不支持的 action：${action}（支持 ${[...IDA_HEADLESS_ACTIONS].join(' / ')}）`,
      )
    }
    if (IDA_TARGET_REQUIRED_ACTIONS.has(action)) {
      const target = record.target
      if (typeof target !== 'string' || !target.trim() || target.trim() === '-') {
        throw new Error(
          `ida_headless action=${action} 需要 input.target（函数名或 0x 地址；info/funcs/strings/imports/exports 才可填 -）`,
        )
      }
    }
    if (typeof record.format === 'string' && !['json', 'text'].includes(record.format.trim())) {
      throw new Error(`ida_headless input.format 只支持 json 或 text，收到：${record.format}`)
    }
  }
  for (const field of spec.fields) {
    const value = record[field]
    if (value === undefined || value === null) throw new Error(`缺少必填字段：input.${field}`)
    if (typeof value === 'number' && Number.isFinite(value)) continue
    if (typeof value === 'boolean') continue
    if (typeof value !== 'string') throw new Error(`input.${field} 必须是字符串（数字/布尔会自动转字符串）`)
    if (!value.trim()) throw new Error(`input.${field} 不能为空字符串`)
  }
  if (extraArgsProfile && !spec.fields.includes('extra_args')) {
    validateExtraArgs(spec, record)
  }
}

function validateOptionalNonEmptyString(record: Record<string, unknown>, key: string): void {
  const value = record[key]
  if (value === undefined || value === null) return
  if (typeof value !== 'string') throw new Error(`input.${key} 必须是字符串`)
  if (!value.trim()) throw new Error(`input.${key} 不能为空字符串`)
}

export function validateBuiltinInput(kind: string, input: unknown): void {
  if (typeof input !== 'object' || input === null || Array.isArray(input)) {
    throw new Error('input 必须是 JSON 对象')
  }
  const record = input as Record<string, unknown>
  switch (kind) {
    case 'text_analysis': {
      if (typeof record.mode !== 'string') {
        throw new Error('缺少分析模式：input.mode 必须为 lines、token_frequencies 或 distinct')
      }
      if (!['lines', 'token_frequencies', 'distinct'].includes(record.mode.trim())) {
        throw new Error(`不支持的文本分析模式：${record.mode}（支持 lines、token_frequencies、distinct）`)
      }
      validateOptionalNonEmptyString(record, 'material_id')
      validateOptionalNonEmptyString(record, 'filename')
      break
    }
    case 'inspect': {
      if (record.material_ids !== undefined && record.material_ids !== null) {
        if (!Array.isArray(record.material_ids)) throw new Error('input.material_ids 必须是字符串数组')
        record.material_ids.forEach((item, index) => {
          if (typeof item !== 'string' || !item.trim()) {
            throw new Error(`input.material_ids 第 ${index + 1} 项必须是非空字符串`)
          }
        })
      }
      break
    }
    case 'shell': {
      if (typeof record.command !== 'string' || !record.command.trim()) {
        throw new Error('缺少命令：input.command 必须是非空字符串')
      }
      if (charCount(record.command) > 8000) {
        throw new Error(`命令过长：最多允许 8000 个字符，实际 ${charCount(record.command)} 个`)
      }
      if (record.timeout_secs !== undefined && record.timeout_secs !== null) {
        if (typeof record.timeout_secs !== 'number' || !Number.isFinite(record.timeout_secs) || record.timeout_secs < 0) {
          throw new Error('input.timeout_secs 不能为负数')
        }
      }
      break
    }
    case 'search': {
      if (record.query !== undefined && record.query !== null && typeof record.query !== 'string') {
        throw new Error('input.query 必须是字符串')
      }
      break
    }
    case 'fingerprint':
      validateOptionalNonEmptyString(record, 'material_id')
      validateOptionalNonEmptyString(record, 'filename')
      validateOptionalNonEmptyString(record, 'query')
      break
    case 'dialogue': {
      if (record.question !== undefined && record.question !== null && typeof record.question !== 'string') {
        throw new Error('input.question 必须是字符串')
      }
      break
    }
    case 'model_probe':
      validateOptionalNonEmptyString(record, 'material_id')
      validateOptionalNonEmptyString(record, 'filename')
      validateOptionalNonEmptyString(record, 'focus')
      break
    case 'remote_probe': {
      if (typeof record.target !== 'string' || !record.target.trim()) {
        throw new Error('缺少目标：input.target 必须是非空字符串')
      }
      if (charCount(record.target) > 2048) throw new Error('input.target 不能超过 2048 个字符')
      if (record.mode !== undefined && record.mode !== null) {
        if (typeof record.mode !== 'string' || !['http', 'banner'].includes(record.mode.trim())) {
          throw new Error('input.mode 必须是 http 或 banner')
        }
      }
      if (record.method !== undefined && record.method !== null) {
        if (typeof record.method !== 'string' || !['GET', 'HEAD'].includes(record.method.trim())) {
          throw new Error('input.method 必须是 GET 或 HEAD')
        }
      }
      validateOptionalNonEmptyString(record, 'path')
      validateOptionalNonEmptyString(record, 'focus')
      if (record.analyze !== undefined && record.analyze !== null && typeof record.analyze !== 'boolean') {
        throw new Error('input.analyze 必须是布尔值')
      }
      break
    }
    case 'read_evidence': {
      const kind = typeof record.kind === 'string' ? record.kind.trim() : ''
      if (!['report', 'task_log', 'snapshot_file', 'task_ledger'].includes(kind)) {
        throw new Error('input.kind 必须是 report、task_log、snapshot_file 或 task_ledger')
      }
      if (kind !== 'task_ledger') {
        validateOptionalNonEmptyString(record, 'id')
        if (typeof record.id !== 'string' || !record.id.trim()) {
          throw new Error('缺少 id：该 kind 需要提供 input.id')
        }
      }
      if (kind === 'snapshot_file') {
        if (typeof record.path !== 'string' || !record.path.trim()) {
          throw new Error('snapshot_file 需要提供 input.path')
        }
        if (record.path.startsWith('/') || record.path.includes('..')) {
          throw new Error('input.path 必须是快照内相对路径且不能包含 ..')
        }
      }
      if (record.max_chars !== undefined && record.max_chars !== null) {
        if (
          typeof record.max_chars !== 'number' ||
          !Number.isInteger(record.max_chars) ||
          record.max_chars < 200 ||
          record.max_chars > 20000
        ) {
          throw new Error('input.max_chars 必须是 200 到 20000 的整数')
        }
      }
      break
    }
    default:
      break
  }
}

export class ToolManager {
  private layer: ToolLayerConfig
  private specsValue: ToolSpec[]
  readonly warnings: string[]
  readonly sourcePath?: string

  constructor(layer: ToolLayerConfig = defaultToolLayer(), warnings: string[] = [], sourcePath?: string) {
    this.layer = layer
    this.warnings = warnings
    this.sourcePath = sourcePath
    this.specsValue = this.buildSpecs()
  }

  static fromConfigDir(configDir?: string): ToolManager {
    try {
      const loaded = loadToolsConfigText(configDir)
      const parsed = parseToolLayerText(loaded.text)
      return new ToolManager(parsed.layer, parsed.warnings, loaded.file)
    } catch (error) {
      return new ToolManager(defaultToolLayer(), [
        `无法读取 tools.toml，使用默认工具配置：${(error as Error).message}`,
      ])
    }
  }

  static fromLayer(layer: ToolLayerConfig): ToolManager {
    return new ToolManager(layer)
  }

  private buildSpecs(): ToolSpec[] {
    const disabled = new Set(this.layer.settings.disabled_builtins)
    const out: ToolSpec[] = []
    for (const spec of builtinSpecs()) {
      out.push({ ...spec, enabled: !disabled.has(spec.name) })
    }
    for (const [name, cfg] of Object.entries(this.layer.cli_tools)) {
      try {
        out.push(compileCliSpec(name, cfg))
      } catch {
        // Invalid entries are filtered at load; keep defensive skip.
      }
    }
    return out
  }

  reload(configDir?: string): void {
    try {
      const loaded = loadToolsConfigText(configDir)
      const parsed = parseToolLayerText(loaded.text)
      this.layer = parsed.layer
      this.warnings.splice(0, this.warnings.length, ...parsed.warnings)
      this.specsValue = this.buildSpecs()
    } catch (error) {
      this.layer = defaultToolLayer()
      this.warnings.splice(
        0,
        this.warnings.length,
        `无法读取 tools.toml，使用默认工具配置：${(error as Error).message}`,
      )
      this.specsValue = this.buildSpecs()
    }
  }

  layerConfig(): ToolLayerConfig {
    return this.layer
  }

  specs(): ToolSpec[] {
    return this.specsValue.map(spec => ({ ...spec }))
  }

  enabledSpecs(): ToolSpec[] {
    return this.specsValue.filter(spec => spec.enabled).map(spec => ({ ...spec }))
  }

  findByName(name: string): ToolSpec | undefined {
    return this.specsValue.find(spec => spec.name === name)
  }

  resolveTool(name: string): ToolSpec {
    const spec = this.findByName(name)
    if (!spec) throw new Error(`未找到工具：${name}`)
    if (!spec.enabled) throw new Error(`工具已禁用：${name}`)
    return spec
  }

  promptCatalog(): string {
    return this.enabledSpecs()
      .map(spec => `- ${spec.name}: ${spec.prompt_usage}`)
      .join('\n')
  }

  validateNamedInput(name: string, input: unknown): void {
    const spec = this.resolveTool(name)
    if (spec.kind === 'custom') validateCustomToolInput(spec, input)
    else validateBuiltinInput(spec.kind, input)
  }

  renderCommand(spec: ToolSpec, input: unknown): string {
    if (spec.source !== 'cli' || !spec.cli) {
      throw new Error(`工具 ${spec.name} 不支持自定义命令模板`)
    }
    if (!spec.enabled) throw new Error(`工具已禁用：${spec.name}`)
    validateCustomToolInput(spec, input)
    const record = normalizeCustomToolInput(spec, input)
    const renderedArgs = renderCommandTemplate(spec.cli.args_template, record)
    // Validated allowlisted extra args are appended after the fixed template
    // and shell-quoted exactly like template placeholders (never concatenated raw).
    const extraArgs = validateExtraArgs(spec, record)
    const path = escapeShellArg(spec.cli.path.trim())
    const parts = [path]
    if (renderedArgs.trim()) parts.push(renderedArgs)
    if (extraArgs.length) parts.push(extraArgs.map(escapeShellArg).join(' '))
    return parts.join(' ')
  }

  statusViews(availability: Record<string, boolean> = {}): ToolView[] {
    return this.specsValue.map(spec => {
      const view: ToolView = {
        kind: spec.kind,
        name: spec.name,
        title: spec.title,
        description: spec.description,
        prompt_usage: spec.prompt_usage,
        requires_materials: spec.requires_materials,
        network: spec.network,
        side_effects: [...spec.side_effects],
        default_timeout_secs: spec.default_timeout_secs,
        source: spec.source,
        scope: spec.scope,
        enabled: spec.enabled,
        timeout_secs: spec.timeout_secs,
        fields: [...spec.fields],
        available: spec.enabled,
        call_via: spec.source === 'cli' ? 'baton_tool_run' : 'native',
        material_upload_required: spec.source === 'cli' ? false : spec.requires_materials,
      }
      if (spec.command_template) view.command_template = spec.command_template
      if (spec.source === 'cli' && spec.cli) {
        if (!existsSync(spec.cli.path)) {
          // Local CLI availability in Baton is configuration-level; report
          // `available: true` but include a non-blocking hint.
          view.unavailable_reason = undefined
        }
      }
      if (spec.enabled && availability[spec.name] === false) {
        view.available = false
        view.unavailable_reason = '依赖模块未配置'
      }
      return view
    })
  }
}

export interface ToolRunResult {
  ok: boolean
  tool: string
  command: string
  exit_code: number | null
  signaled?: string
  stdout: string
  stderr: string
  truncated: boolean
  timeout: boolean
  duration_ms: number
  error?: string
  /** Actionable follow-ups when a non-zero exit / timeout / truncation may hide evidence. */
  hints?: string[]
}

export interface ExecuteOptions {
  cwd: string
  outputLimitBytes?: number
  signal?: AbortSignal
}

/** Execute an enabled local CLI tool inside cwd (sanitized environment, bounded output). */
export async function executeLocalCliTool(
  manager: ToolManager,
  name: string,
  input: unknown,
  options: ExecuteOptions,
): Promise<ToolRunResult> {
  const started = performance.now()
  let spec: ToolSpec
  try {
    spec = manager.resolveTool(name)
  } catch (error) {
    return {
      ok: false,
      tool: name,
      command: '',
      exit_code: null,
      stdout: '',
      stderr: '',
      truncated: false,
      timeout: false,
      duration_ms: 0,
      error: (error as Error).message,
    }
  }
  if (spec.source !== 'cli' || !spec.cli) {
    return {
      ok: false,
      tool: name,
      command: '',
      exit_code: null,
      stdout: '',
      stderr: '',
      truncated: false,
      timeout: false,
      duration_ms: 0,
      error: `工具 ${name} 不是本地 CLI 工具（内置任务类型由 Executor 实现，本插件不移植）`,
    }
  }
  if (spec.cli.use_sudo) {
    return {
      ok: false,
      tool: name,
      command: '',
      exit_code: null,
      stdout: '',
      stderr: '',
      truncated: false,
      timeout: false,
      duration_ms: 0,
      error: '暂不支持 use_sudo（未移植本地 sudo 凭据）',
    }
  }
  let command: string
  try {
    command = manager.renderCommand(spec, input)
  } catch (error) {
    return {
      ok: false,
      tool: name,
      command: '',
      exit_code: null,
      stdout: '',
      stderr: '',
      truncated: false,
      timeout: false,
      duration_ms: 0,
      error: (error as Error).message,
    }
  }
  const cap = Math.max(1, options.outputLimitBytes ?? 1024 * 1024)
  const timeoutSecs = Math.max(1, spec.timeout_secs ?? CLI_TIMEOUT_DEFAULT_SECS)
  const env: Record<string, string> = {
    PATH: process.env.PATH || '/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin',
    HOME: options.cwd,
    TMPDIR: process.env.TMPDIR || '/tmp',
    LANG: 'C.UTF-8',
    LC_ALL: 'C.UTF-8',
    TERM: 'xterm',
  }
  if (process.env.DOCKER_HOST) env.DOCKER_HOST = process.env.DOCKER_HOST

  return await new Promise<ToolRunResult>(resolve => {
    let timer: ReturnType<typeof setTimeout> | undefined
    let killTimer: ReturnType<typeof setTimeout> | undefined
    let finished = false
    let timedOut = false
    let truncated = false
    const stdoutChunks: Buffer[] = []
    const stderrChunks: Buffer[] = []
    let stdoutBytes = 0
    let stderrBytes = 0
    let child: ReturnType<typeof spawn>
    try {
      child = spawn('sh', ['-c', command], {
        cwd: options.cwd,
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
        detached: process.platform !== 'win32',
      })
    } catch (error) {
      resolve({
        ok: false,
        tool: name,
        command,
        exit_code: null,
        stdout: '',
        stderr: '',
        truncated: false,
        timeout: false,
        duration_ms: Math.round(performance.now() - started),
        error: `无法启动命令：${(error as Error).message}`,
      })
      return
    }
    const append = (chunks: Buffer[], current: number, chunk: Buffer): number => {
      if (current >= cap) {
        truncated = true
        return current
      }
      const remaining = cap - current
      if (chunk.length <= remaining) {
        chunks.push(chunk)
        return current + chunk.length
      }
      truncated = true
      chunks.push(chunk.subarray(0, remaining))
      return cap
    }
    child.stdout?.on('data', (chunk: Buffer) => {
      stdoutBytes = append(stdoutChunks, stdoutBytes, chunk)
    })
    child.stderr?.on('data', (chunk: Buffer) => {
      stderrBytes = append(stderrChunks, stderrBytes, chunk)
    })
    const killGroup = (signal: NodeJS.Signals): void => {
      if (child.pid === undefined) return
      try {
        if (process.platform !== 'win32') process.kill(-child.pid, signal)
        else child.kill(signal)
      } catch {
        try {
          child.kill(signal)
        } catch {
          // ignore
        }
      }
    }
    const finish = (result: Partial<ToolRunResult>): void => {
      if (finished) return
      finished = true
      if (timer) clearTimeout(timer)
      if (killTimer) clearTimeout(killTimer)
      options.signal?.removeEventListener('abort', onAbort)
      const stdout = Buffer.concat(stdoutChunks).toString('utf8')
      const stderr = Buffer.concat(stderrChunks).toString('utf8')
      const ok = result.ok ?? false
      const hints: string[] = []
      if (timedOut) {
        hints.push('命令超时：已捕获的 stdout/stderr 仍可能包含命中，请先检查；必要时缩小范围或提高 timeout。')
      }
      if (truncated) {
        hints.push('输出达到上限被截断：stdout/stderr 仅保留前部，命中可能被截掉；请缩小范围、降低输出量或改用输出更小的工具。')
      }
      if (!ok && !timedOut && !result.signaled) {
        hints.push('命令非零退出：退出码不等于“无结果”，stdout/stderr 仍可能是有效证据。')
      }
      const tags = spec.cli.tags ?? []
      if (tags.includes('web') && tags.includes('scanner') && (!ok || !stdout.trim() || timedOut || truncated)) {
        hints.push(
          'Web 扫描提示：先对随机不存在路径取基线判断硬/软 404；不要用 -fl/-fw 过滤 200 二进制（zip 常是 1 行 1 词）；检查响应原始字节/魔数（如 PK\\x03\\x04）；若命令带 -fc/-fs/-fl/-fw 等过滤，去掉过滤重跑一次核对；需要 -ac/--exclude-length/-e 时优先用受控 extra_args（ffuf 如 ["-ac","-e",".zip,.bak"]；gobuster 如 ["--exclude-length","28","-x","zip,bak"]；feroxbuster 如 ["-x","zip,bak"]；dirsearch 如 ["-e","zip,bak","-f"]），白名单外参数改用 bash 执行并保留原始输出。',
        )
      }
      const pcapLike = tags.includes('pcap') || /\.pcap(?:ng)?\b/i.test(command)
      const pcapLimited =
        /packets: 0 processed|reached=(?:max_packets|max_seconds)|\[output truncated:/.test(stdout)
      if (pcapLike && (!ok || !stdout.trim() || timedOut || truncated || pcapLimited)) {
        hints.push(
          'pcap 分诊提示：先跑 mode=overview 查看协议分布、时间范围与全部端口的会话，再按需选 conversations/streams/dns/http/strings；单次空/非零/超时/截断不等于无数据，请检查 stderr、max_packets 上限与输出截断；大文件可用 bash 调 scripts/tools/pcap_triage.py 并加 --max-packets/--top 缩小范围。',
        )
      }
      resolve({
        ok,
        tool: name,
        command,
        exit_code: result.exit_code ?? null,
        signaled: result.signaled,
        stdout,
        stderr,
        truncated,
        timeout: timedOut,
        duration_ms: Math.round(performance.now() - started),
        error: result.error,
        ...(hints.length ? { hints } : {}),
      })
    }
    const requestKill = (): void => {
      if (killTimer) return
      killGroup('SIGTERM')
      killTimer = setTimeout(() => killGroup('SIGKILL'), 500)
    }
    const onAbort = (): void => {
      requestKill()
    }
    options.signal?.addEventListener('abort', onAbort, { once: true })
    if (options.signal?.aborted) requestKill()
    timer = setTimeout(() => {
      timedOut = true
      requestKill()
    }, timeoutSecs * 1000)
    child.on('error', error => {
      finish({ ok: false, error: `无法启动命令：${error.message}` })
    })
    child.on('close', (code, signal) => {
      if (timedOut) {
        finish({ ok: false, exit_code: code, error: `命令执行超时（${timeoutSecs} 秒）` })
        return
      }
      if (signal) {
        finish({ ok: false, exit_code: code, signaled: signal, error: `进程被信号 ${signal} 终止` })
        return
      }
      finish({ ok: code === 0, exit_code: code, error: code === 0 ? undefined : `命令退出码 ${code}` })
    })
  })
}

export function fileExists(path: string): boolean {
  try {
    return statSync(path).isFile()
  } catch {
    return false
  }
}
