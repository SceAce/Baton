import { statSync } from 'node:fs'
import type { Context } from '@deepseek-ai/cordis'
import { registerGuidance, type SystemPromptLike } from './guidance.ts'
import { detectCandidatesInText } from './observer.ts'
import { FingerprintAutoCache, buildSituationDigest } from './fingerprint/auto.ts'
import { resolveReference } from './fingerprint/release.ts'
import { registerPanelRoutes } from './panel.ts'
import { defaultSharePolicy, makeSharePolicy } from './privacy.ts'
import { createRuntimeHolder, type PluginRuntime, type RuntimeHolder } from './runtime.ts'
import { shouldAutoStart } from './service.ts'
import { executeLocalCliTool } from './tools.ts'
import type {
  DialogueRequest,
  FingerprintInput,
  KbReferenceView,
} from './types.ts'
import { nonEmpty } from './util.ts'

export const name = 'baton-layers'
// `tools` is always required; optional services (webServer, sessions, agents)
// are read via ctx.get so the plugin still loads in headless profiles.
export const inject = ['tools']

function sessionIdFromAgent(agent: unknown): string | undefined {
  const record = asRecord(agent)
  if (typeof record.id === 'string' && record.id) return record.id
  const session = record.session
  if (typeof session === 'object' && session !== null) {
    const sessionRecord = asRecord(session)
    if (typeof sessionRecord.id === 'string' && sessionRecord.id) return sessionRecord.id
  }
  return undefined
}

function contentText(content: unknown): string {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  let out = ''
  for (const block of content) {
    if (typeof block === 'string') {
      out += `${block}\n`
      continue
    }
    const record = asRecord(block)
    if (record.type === 'text' && typeof record.text === 'string') {
      out += `${record.text}\n`
    } else if (record.type === 'image') {
      // Image blocks carry binary data; only note their presence.
      out += '[image]\n'
    }
  }
  return out
}

/** Keep the auto-fingerprint digest focused on technical evidence: drop
 *  injected system reminders, URLs (including access_url), env-style JSON and
 *  other non-technical noise before hashing/pre-warming. */
/**
 * Keep the auto-fingerprint digest focused on technical evidence: drop
 * injected system reminders, URLs (including access_url), env-style JSON,
 * attachment metadata, raw directory listings, local paths and flag-shaped
 * values before hashing/pre-warming.
 */
export function digestSafeText(text: string, max: number): string {
  let s = (text ?? '').replace(/<system-reminder>[\s\S]*?<\/system-reminder>/gi, ' ')
  s = s.replace(/https?:\/\/[^\s"'<>]+/gi, '[url]')
  s = s.replace(/"?\b(?:access_url|base_url|api_key|token|password|secret)\b"?\s*[:=]\s*"?[^",}\s]+"?/gi, '[redacted]')
  s = s.replace(/[A-Za-z0-9_]*\{[A-Za-z0-9_!@#$%^&*+=:;,.?/\-]{6,200}\}/g, '[redacted]')
  // Attachment metadata (file_id/expires_at/...), raw `ls -la` listings and
  // local absolute paths are operational noise: they leaked into peek digests
  // during earlier CTF runs without helping retrieval. Keep technical evidence.
  s = s.replace(
    /"?\b(?:attachment|file_id|file_name|mime_type|expires_at|attachment_id)\b"?\s*[:=]\s*(?:\{[^{}]*\}|"(?:[^"\\]|\\.)*"|[^,\s}]+)/gi,
    '[attachment-meta]',
  )
  s = s.replace(/(?:^|\n)[ \t]*(?:total\s+\d+|[-dlcbps][-rwxst]{9}\s+\d+[^\n]*)/g, '\n[listing]')
  s = s.replace(/\/(?:home|root|tmp|var|opt|workspace)\/[\w./@+-]+/g, '[path]')
  s = s.replace(/\s+/g, ' ').trim()
  return s.slice(0, max)
}

/** Extract text from a tool execution result (success or failure) as real
 *  newline-separated string leaves, not JSON-escaped source. */
function toolResultText(result: unknown): string {
  const record = asRecord(result)
  const parts: string[] = []
  const value = record.value
  // DSH tool results usually carry both a rendered `content` (Baton tools
  // pretty-print JSON) and the raw `value`. When content is exactly the JSON
  // rendering of value, scanning it would re-read the same strings with JSON
  // escapes (`\n` glue) and produce `nflag{...}` duplicates; scan value leaves
  // only in that case.
  let valueJson: string | undefined
  if (value !== undefined) {
    try {
      valueJson = JSON.stringify(value)
    } catch {
      valueJson = undefined
    }
  }
  let content = contentText(record.content)
  if (content && valueJson !== undefined) {
    try {
      const parsed = JSON.parse(content) as unknown
      if (JSON.stringify(parsed) === valueJson) content = ''
    } catch {
      // Not JSON (or mixed prose): scan it as plain text.
    }
  }
  if (content) parts.push(content)
  if (value !== undefined) {
    collectStringLeaves(value, parts)
  }
  if (record.isError === true) {
    const error = asRecord(record.error)
    if (typeof error.message === 'string') parts.push(error.message)
  }
  return parts.join('\n')
}

/** Collect string leaves recursively, preserving real newlines in values. */
function collectStringLeaves(value: unknown, out: string[], depth = 0): void {
  if (depth > 12) return
  if (typeof value === 'string') {
    if (value) out.push(value)
    return
  }
  if (Array.isArray(value)) {
    for (const item of value) collectStringLeaves(item, out, depth + 1)
    return
  }
  if (typeof value === 'object' && value !== null) {
    for (const item of Object.values(value as Record<string, unknown>)) {
      collectStringLeaves(item, out, depth + 1)
    }
  }
}

export interface BatonLayersConfig {
  /** Plugin config directory; defaults to `$DSH_HOME/config/baton-layers`. */
  configDir?: string
}

/**
 * Schedule the local embedding service when the fingerprint backend needs it.
 * Returns whether a start attempt was scheduled; never throws or blocks.
 */
export function maybeAutoStartEmbedding(
  runtime: Pick<PluginRuntime, 'config' | 'embeddingService'>,
): boolean {
  try {
    if (!shouldAutoStart(runtime.config.fingerprint, runtime.config.embedding_service)) return false
    void runtime.embeddingService
      .ensureStarted(runtime.config.embedding_service)
      .catch(() => undefined)
    return true
  } catch {
    return false
  }
}

interface ToolDefinitionLike {
  name: string
  description: string
  parameters: Record<string, unknown>
  output: {
    schema: Record<string, unknown>
    render: (args: unknown, value: unknown) => Array<{ type: 'text'; text: string }>
  }
  execute: (args: unknown, exec?: unknown) => Promise<unknown>
}

function jsonSafe<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return {}
  return value as Record<string, unknown>
}

function stringArray(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  return value.filter((item): item is string => typeof item === 'string')
}

function optionalString(value: unknown): string | undefined {
  return typeof value === 'string' ? nonEmpty(value) : undefined
}

function optionalBoolean(value: unknown): boolean | undefined {
  return typeof value === 'boolean' ? value : undefined
}

function textRender(value: unknown): Array<{ type: 'text'; text: string }> {
  return [{ type: 'text', text: typeof value === 'string' ? value : JSON.stringify(value, null, 2) }]
}

function toParameterJsonSchema(parameters: Record<string, unknown>): Record<string, unknown> {
  const properties: Record<string, unknown> = {}
  const required: string[] = []
  for (const [key, raw] of Object.entries(parameters)) {
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
      properties[key] = raw
      continue
    }
    const { required: isRequired, ...schema } = raw as Record<string, unknown>
    if (isRequired === true) required.push(key)
    properties[key] = schema
  }
  const schema: Record<string, unknown> = { type: 'object', properties }
  if (required.length > 0) schema.required = required
  return schema
}

function makeTool(
  name: string,
  description: string,
  parameters: Record<string, unknown>,
  execute: (args: unknown, exec?: unknown) => Promise<unknown>,
): ToolDefinitionLike {
  return {
    name,
    description,
    // Raw ToolDefinition expects JSON Schema; our call sites use defineTool's
    // implicit property-map DSL, so compile it explicitly.
    parameters: toParameterJsonSchema(parameters),
    output: {
      schema: { description: 'JSON result from Baton layer' },
      render: (_args: unknown, value: unknown) => textRender(value),
    },
    execute,
  }
}

function resolveSessionCwd(ctx: Context, exec: unknown): string {
  try {
    const agent = asRecord(exec).agent
    if (agent && typeof agent === 'object') {
      const wd = (ctx as unknown as { get?: (key: string) => unknown }).get?.('workingDirectory') as
        | { get?: (session: unknown) => string }
        | undefined
      const session = (agent as { session?: unknown }).session
      if (wd?.get && session) {
        const cwd = wd.get(session)
        if (typeof cwd === 'string' && cwd) return cwd
      }
    }
  } catch {
    // Fall through to process cwd.
  }
  return process.cwd()
}

function ensureDirectory(cwd: string): string {
  try {
    if (statSync(cwd).isDirectory()) return cwd
  } catch {
    // ignore
  }
  return process.cwd()
}

export function apply(ctx: Context, rawConfig: BatonLayersConfig = {}): void {
  const configDir = optionalString(asRecord(rawConfig).configDir)
  const holder: RuntimeHolder = createRuntimeHolder(configDir)
  const rt = () => holder.runtime
  const autoFp = new FingerprintAutoCache({
    // Auto pre-warm uses one bounded primary call: the evidence→symptom trap
    // supplement would double latency and exceed the peek budget, and the
    // auto snapshot only forwards primary `candidates`.
    match: digest => rt().fingerprint.matchText(digest, defaultSharePolicy(), { trapSupplement: false }),
  })
  const autoSeeds = new Map<string, { goal: string; observations: string[]; hypothesis: string }>()
  const autoToolNames = new Map<string, string>()

  // Stop a panel-started embedding process when the plugin unloads; otherwise
  // the Python model (about 1 GB of RAM) would outlive the profile that owns it.
  try {
    const effectFn = (ctx as unknown as { effect?: (fn: () => () => void, label?: string) => unknown }).effect
    if (typeof effectFn === 'function') {
      effectFn.call(ctx, () => () => { rt().embeddingService.dispose() }, 'baton-layers: embedding service')
    }
  } catch {
    // Composition without ctx.effect: the process is left to its own lifetime.
  }

  // Observer: listen to every finalized tool result (including MCP, bash, fs)
  // and surface flag-like strings for human confirmation. Observer failures
  // must never break a tool call, so every step is guarded.
  try {
    const onFn = (ctx as unknown as { on?: (event: string, listener: (...args: unknown[]) => unknown) => unknown }).on
    if (typeof onFn === 'function') {
      onFn.call(ctx, 'tools/result', (exec: unknown, result: unknown) => {
        try {
          if (asRecord(result).isError === true) return
          const execRecord = asRecord(exec)
          const toolName = typeof execRecord.name === 'string' ? execRecord.name : 'tool'
          // Public search snippets are external, untrusted reference text (and
          // frequently contain code such as `AbstractAdapter{}`); they are not
          // evidence of a challenge flag, so keep them out of the candidate pool.
          if (toolName === 'baton_search') return
          const callId = typeof execRecord.callId === 'string' ? execRecord.callId : undefined
          const sessionId = sessionIdFromAgent(execRecord.agent)
          const text = toolResultText(result)
          if (!text || !detectCandidatesInText(text).length) return
          rt().observer.store(sessionId).ingestToolResult({ toolName, callId, sessionId, text })
        } catch {
          // Observer must never affect the tool pipeline.
        }
      })
      // Scan text-bearing arguments too (e.g. bash commands / written files),
      // which often contain the flag before a tool echoes it back. Input scans
      // use stricter template/code filters; `ctf2_submit_flag` arguments are a
      // submission echo, not new evidence, so they are skipped entirely.
      onFn.call(ctx, 'tools/pre-execute', (exec: unknown, next: unknown) => {
        try {
          const execRecord = asRecord(exec)
          const toolName = typeof execRecord.name === 'string' ? execRecord.name : 'tool'
          if (toolName !== 'baton_search' && toolName !== 'ctf2_submit_flag') {
            const callId = typeof execRecord.callId === 'string' ? execRecord.callId : undefined
            const sessionId = sessionIdFromAgent(execRecord.agent)
            const leaves: string[] = []
            collectStringLeaves(execRecord.arguments ?? {}, leaves)
            const text = leaves.join('\n')
            if (text && text.length <= 200_000 && detectCandidatesInText(text, { source: 'input' }).length) {
              rt().observer.store(sessionId).ingestToolResult({
                toolName,
                callId: callId ? `${callId}:input` : undefined,
                sessionId,
                text,
                kind: 'input',
              })
            }
          }
        } catch {
          // ignore observer failures
        }
        return typeof next === 'function' ? (next as () => unknown)() : Promise.resolve({ kind: 'allow' })
      })
    }
  } catch {
    // tools/result hook unavailable in this composition; observer still works via panel API.
  }

  // Auto-fingerprint cache: derive a per-session situation digest from the
  // durable session event feed. A 30s ticker only pre-warms the cache for a
  // digest that changed; nothing is pushed into the conversation. The cache
  // is read only by baton_fingerprint_peek (see below).
  try {
    const onFn = (ctx as unknown as { on?: (event: string, listener: (...args: unknown[]) => unknown) => unknown }).on
    if (typeof onFn === 'function') {
      onFn.call(ctx, 'session/event', (session: unknown, rawEvent: unknown) => {
        try {
          const sessionId = optionalString(asRecord(session).id)
          if (!sessionId) return
          const event = asRecord(rawEvent)
          const type = typeof event.type === 'string' ? event.type : ''
          const data = asRecord(event.data)
          let seed = autoSeeds.get(sessionId)
          if (!seed) {
            seed = { goal: '', observations: [], hypothesis: '' }
            autoSeeds.set(sessionId, seed)
          }
          if (type === 'user/message') {
            const text = contentText(data.content).trim()
            if (text) seed.goal = digestSafeText(text, 300)
          } else if (type === 'assistant/message') {
            const text = contentText(asRecord(data.message).content).trim()
            if (text) seed.hypothesis = digestSafeText(text, 300)
          } else if (type === 'tool/call') {
            const callId = optionalString(data.callId)
            if (callId && typeof data.name === 'string') autoToolNames.set(callId, data.name)
            return
          } else if (type === 'tool/result') {
            // Calling peek/match itself must not change the digest; otherwise
            // every peek would invalidate its own cache.
            const callId = optionalString(asRecord(asRecord(data.message).source).callId)
            if (callId && autoToolNames.get(callId)?.startsWith('baton_')) return
            const text = contentText(asRecord(data.message).content).trim()
            if (text) seed.observations = [...seed.observations.slice(-1), digestSafeText(text, 200)]
          } else {
            return
          }
          const seq = typeof event.seq === 'number' ? event.seq : 0
          autoFp.setState(sessionId, seq, buildSituationDigest(seed))
        } catch {
          // Auto fingerprint must never affect session events.
        }
      })
    }
  } catch {
    // session/event hook unavailable: peek still works after an explicit setState.
  }
  try {
    const effectFn = (ctx as unknown as { effect?: (fn: () => () => void, label?: string) => unknown }).effect
    if (typeof effectFn === 'function') {
      effectFn.call(ctx, () => {
        autoFp.startTicker()
        return () => autoFp.dispose()
      }, 'baton-layers: fingerprint auto cache')
    }
  } catch {
    // no ctx.effect: the ticker is optional (peek does a synchronous refresh anyway)
  }

  // Register optional panel API routes when the web server service is present.
  try {
    const injectFn = (ctx as unknown as { inject?: (deps: string[], callback: (child: unknown) => void) => unknown })
      .inject
    if (typeof injectFn === 'function') {
      injectFn.call(ctx, ['webServer'], (webCtx: unknown) => {
        registerPanelRoutes(webCtx, holder)
        // The web profile owns the long-lived DSH process; bring the local
        // embedding endpoint up in the background when the fingerprint backend
        // needs it. Never blocks plugin load and never throws into the host.
        maybeAutoStartEmbedding(rt())
      })
    }
  } catch {
    // Headless/profile without webServer: panel routes simply do not exist.
  }

  // Contribute a routing section to the model's system prompt. Without a
  // nudge the model picks bash/web_search/MCP tools it already knows and the
  // layers see no traffic. The section's text is resolved at assembly time
  // from the live runtime, so `guidance.enabled`/`extra` saved in the panel
  // take effect on the next request without re-registering or restarting.
  try {
    const injectFn = (ctx as unknown as { inject?: (deps: string[], callback: (child: unknown) => void) => unknown })
      .inject
    if (typeof injectFn === 'function') {
      injectFn.call(ctx, ['systemPrompt'], (promptCtx: unknown) => {
        const prompt = (promptCtx as { systemPrompt?: SystemPromptLike }).systemPrompt
        return registerGuidance(prompt, () => rt().config.guidance)
      })
    }
  } catch {
    // Composition without dsh-system-prompt: no guidance section, tools still work.
  }

  const register = (definition: ToolDefinitionLike): void => {
    const registerFn = (ctx as unknown as { tools?: { register?: (tool: unknown) => unknown } })
      .tools?.register
    if (typeof registerFn !== 'function') {
      throw new Error('dsh tools 服务不可用：请确认 profile 已挂载 @deepseek-ai/dsh-tools')
    }
    registerFn.call((ctx as unknown as { tools: unknown }).tools, definition)
  }

  register(
    makeTool(
      'baton_fingerprint_status',
      '查看 Baton 指纹层知识库加载状态（只做本地文件校验，不发起网络请求、不调用模型）。',
      {},
      async () => {
        const fingerprint = rt().fingerprint
        const status = fingerprint.localStatus()
        return jsonSafe({
          ok: status.ok,
          backend: fingerprint.backendName(),
          configured: fingerprint.isConfigured(),
          status: status.status,
        })
      },
    ),
  )

  register(
    makeTool(
      'baton_fingerprint_match',
      'Baton 指纹层：把当前掌握的任何信息拿到知识库匹配，获取提示/技术/教程类参考（全流程可用，不限开局）。text 传入自由文本线索（魔数、报错、函数名、疑似算法、命令输出片段、假设等）；filename/kind/probe/local_text 用于材料结构化匹配。返回候选、分数、来源、匹配字段与固定 KB 引用；候选还带可执行卡片字段（when/steps/verify/pitfalls/negative_result_checks/commands/trap_tags/difficulty/evidence_wp，旧卡或空字段会省略）。遇到“工具说没有/扫不到/失败”时把症状也作为 text 检索 trap 卡。对证据型查询（主候选未含 trap 卡时），还会额外返回 `trap_candidates`（仅 `tech_kind=trap` 的防坑卡）与可复用的 `trap_query`；主 `candidates` 排序不变，请交叉核对 trap 卡再定结论。候选是线索，需自行验证。支持 local/embedding/local_model 与 hybrid 融合。',
      {
        text: { type: 'string', description: '可选：自由文本线索（魔数、报错、函数名、疑似算法、命令输出片段、假设、想确认的技术方向等）；全流程随时可用。可与 filename/kind/probe 同时传，会合并成一次查询' },
        filename: { type: 'string', description: '可选：材料文件名（没有实际文件名时也可省略；只传 text 即文本检索）' },
        material_id: { type: 'string', description: '可选：材料 ID' },
        kind: { type: 'string', description: '可选：材料类型（text/elf/archive/image/pdf/binary/document/other）' },
        local_text: { type: 'string', description: '可选：材料文本内容（仅在允许分享或 local/local_model 语义下使用）' },
        share_allowed: { type: 'boolean', description: '可选：材料文本是否允许外发（embedding 模式需要 true 才包含 local_text）' },
        probe: {
          type: 'object',
          additionalProperties: true,
          properties: {},
          description: '可选：Probe 元数据 JSON 对象（extension/mime/elf/archive/pdf/image/text）。额外的字符串观察可放 notes[]，或任意自定义键（如 binary_strings[]/contents[]），都会并入查询',
        },
        private_markers: {
          type: 'array',
          items: { type: 'string' },
          description: '可选：需要脱敏的私有标记列表',
        },
      },
      async args => {
        const a = asRecord(args)
        const policy = makeSharePolicy(stringArray(a.private_markers))
        const text = typeof a.text === 'string' ? a.text : ''
        const filename = typeof a.filename === 'string' ? a.filename : ''
        const hasMaterial = Boolean(
          filename.trim() ||
            optionalString(a.material_id) ||
            optionalString(a.kind) ||
            (typeof a.local_text === 'string' && a.local_text.trim()) ||
            (typeof a.probe === 'object' && a.probe !== null && Object.keys(asRecord(a.probe)).length > 0),
        )
        if (!text.trim() && !hasMaterial) {
          return jsonSafe({
            status: 'error',
            candidates: [],
            backend: rt().fingerprint.backendName(),
            error: '需要提供 text 或 filename',
            duration_ms: 0,
            external_calls: 0,
          })
        }
        // A pure clue (no material fields) uses the free-text path. When the
        // model supplies both structured material fields and a `text` clue —
        // the normal mid-solve case — the clue is folded into the material
        // query instead of discarding the structured half.
        if (!hasMaterial) {
          return jsonSafe(await rt().fingerprint.matchText(text, policy))
        }
        const input: FingerprintInput = {
          filename: filename.trim() || optionalString(a.material_id) || 'text',
          material_id: optionalString(a.material_id),
          kind: optionalString(a.kind) ?? 'text',
          local_text: typeof a.local_text === 'string' ? a.local_text : undefined,
          share_allowed: optionalBoolean(a.share_allowed) ?? false,
          probe: typeof a.probe === 'object' && a.probe !== null ? asRecord(a.probe) : {},
          ...(text.trim() ? { text } : {}),
        }
        return jsonSafe(await rt().fingerprint.matchMaterial(input, policy))
      },
    ),
  )

  register(
    makeTool(
      'baton_fingerprint_peek',
      '取回本会话后台预热的指纹匹配快照（主候选；不触发证据→症状 trap 补检索）。后台每 30 秒把当前情况摘要成指纹并缓存（不推送消息）；本工具按需返回：缓存命中直接给（含 age_ms 与 digest），状态变了就当场补算（≤4s）；过期只标 stale 不阻塞。需要 trap 卡/症状查询建议时调用 `baton_fingerprint_match`。',
      {},
      async (_args, exec) => {
        const sessionId = sessionIdFromAgent(asRecord(exec).agent)
        if (!sessionId) {
          return jsonSafe({
            source: 'none', stale: false, age_ms: null, digest_hash: null,
            status: 'no_state', candidates: [],
          })
        }
        return jsonSafe(await autoFp.peek(sessionId))
      },
    ),
  )

  register(
    makeTool(
      'baton_kb_resolve_reference',
      '解析 Baton KB 固定版本历史引用，遵守当前 policy 撤回策略并校验归档发布包；不会用当前版本替代缺失历史版本。',
      {
        ref_id: { type: 'string', required: true, description: '引用 ID' },
        kb_id: { type: 'string', required: true, description: 'KB 条目 ID' },
        release_id: { type: 'string', required: true, description: '引用对应的发布版本 ID（legacy_unresolved 可传 legacy_unresolved）' },
        kb_revision: { type: 'number', description: '引用版本号（legacy 引用传 0）' },
        catalog_id: { type: 'string', description: 'catalog_id' },
        content_sha256: { type: 'string', description: '内容哈希' },
        display_excerpt: { type: 'string', description: '当时保存的摘录（可选）' },
        display_excerpt_sha256: { type: 'string', description: '摘录哈希（可选）' },
        legacy_unresolved: { type: 'boolean', description: '是否为未解析的历史引用' },
        authorized: { type: 'boolean', description: '是否允许读取引用内容；默认 false（只返回 forbidden）' },
      },
      async args => {
        const a = asRecord(args)
        const refId = optionalString(a.ref_id)
        const kbId = optionalString(a.kb_id)
        const releaseId = optionalString(a.release_id)
        if (!refId || !kbId || !releaseId) {
          throw new Error('缺少必填字段：ref_id/kb_id/release_id')
        }
        const reference: KbReferenceView = {
          ref_id: refId,
          kb_id: kbId,
          release_id: releaseId,
          catalog_id: optionalString(a.catalog_id) ?? '',
          kb_revision: typeof a.kb_revision === 'number' ? a.kb_revision : 0,
          content_sha256: optionalString(a.content_sha256) ?? '',
          relation: 'context',
          applicability: 'unknown',
          record_type: 'cited',
          display_excerpt: optionalString(a.display_excerpt),
          display_excerpt_sha256: optionalString(a.display_excerpt_sha256),
          legacy_unresolved: optionalBoolean(a.legacy_unresolved) ?? false,
        }
        const authorized = optionalBoolean(a.authorized) ?? false
        return jsonSafe(resolveReference(rt().config.fingerprint, reference, authorized))
      },
    ),
  )

  register(
    makeTool(
      'baton_dialogue_ask',
      '调用 Baton 对话层：小模型先整理可分享背景，再由推理模型给出结构化建议与依据。输入会按 SharePolicy 脱敏；建议只作参考，不直接改写事实或创建任务。',
      {
        question: { type: 'string', description: '问题（可选；与 context 至少一个非空）' },
        context: { type: 'string', description: '可分享的背景资料（可选）' },
        private_markers: {
          type: 'array',
          items: { type: 'string' },
          description: '可选：需要脱敏的私有标记列表',
        },
      },
      async args => {
        const a = asRecord(args)
        const req: DialogueRequest = {
          question: typeof a.question === 'string' ? a.question : '',
          context: typeof a.context === 'string' ? a.context : '',
          share: stringArray(a.private_markers).length
            ? makeSharePolicy(stringArray(a.private_markers))
            : defaultSharePolicy(),
        }
        return jsonSafe(await rt().dialogue.consult(req))
      },
    ),
  )

  register(
    makeTool(
      'baton_search',
      '调用 Baton 搜索层查询公开搜索服务，返回合并重复来源后的摘要与原始链接；查询会按 SharePolicy 脱敏，并自动剥离当前赛事/赛季噪声与填充词（保留版本/CVE/引号/附件名/标识符，详细保留可配 event_terms，改写后原文会作为 DeepSeek ori_question）。返回实际发送的 query 与改写说明，区分未配置、超时、错误与无结果。',
      {
        query: { type: 'string', required: true, description: '可公开搜索的查询词（发送前会脱敏）' },
        private_markers: {
          type: 'array',
          items: { type: 'string' },
          description: '可选：需要脱敏的私有标记列表',
        },
      },
      async args => {
        const a = asRecord(args)
        const query = typeof a.query === 'string' ? a.query : ''
        const outcome = await rt().search.search({
          query,
          share: stringArray(a.private_markers).length
            ? makeSharePolicy(stringArray(a.private_markers))
            : defaultSharePolicy(),
        })
        return jsonSafe(outcome)
      },
    ),
  )

  register(
    makeTool(
      'baton_tools_list',
      '列出 Baton 工具层的工具目录（内置工具元数据 + tools.toml 中配置的本地 CLI 工具），包含可用性、来源、输入字段与提示用法。',
      {},
      async () => {
        const runtime = rt()
        const availability: Record<string, boolean> = {
          fingerprint: runtime.fingerprint.isConfigured(),
          dialogue: runtime.dialogue.isConfigured(),
          search: runtime.search.isConfigured(),
        }
        const views = runtime.tools.statusViews(availability)
        return jsonSafe({
          count: views.length,
          config_path: runtime.tools.sourcePath ?? null,
          warnings: runtime.tools.warnings,
          tools: views,
        })
      },
    ),
  )

  register(
    makeTool(
      'baton_tool_run',
      '按 Baton 工具层配置执行一个本地 CLI 工具。仅支持 tools.toml 中 enabled 且 scope=local 的工具；参数按模板渲染并做 POSIX shell 转义，使用会话工作目录、干净环境和输出上限。Web fuzz 工具（ffuf/gobuster/dirsearch/feroxbuster）可在 input 里传受控 extra_args（字符串数组，如 ["-ac","-e",".zip,.bak"]；仅白名单 flag 与受控值被接受，未知 flag/含 shell 元字符的值会被拒绝），其余工具不支持 extra_args。路径参数（filename 等）必须传绝对路径：工作目录是当前会话目录，不是此前 bash 里 cd 的目录。内置任务类型（shell/search/等）请使用 dsh 原生工具，不走本入口。',
      {
        name: { type: 'string', required: true, description: 'tools.toml 中的本地 CLI 工具名' },
        input: {
          type: 'object',
          required: true,
          additionalProperties: true,
          description: '工具输入对象，字段必须与 args_template 占位符一致',
          properties: {},
        },
      },
      async (args, exec) => {
        const a = asRecord(args)
        const toolName = optionalString(a.name)
        if (!toolName) throw new Error('缺少必填字段：name')
        const input = a.input
        if (typeof input !== 'object' || input === null || Array.isArray(input)) {
          throw new Error('input 必须是 JSON 对象')
        }
        const cwd = ensureDirectory(resolveSessionCwd(ctx, exec))
        const execRecord = asRecord(exec)
        const signal =
          execRecord.signal instanceof AbortSignal ? execRecord.signal : undefined
        return jsonSafe(
          await executeLocalCliTool(rt().tools, toolName, input, { cwd, signal }),
        )
      },
    ),
  )
}
