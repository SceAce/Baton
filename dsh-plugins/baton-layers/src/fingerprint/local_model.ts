import { existsSync, readFileSync } from 'node:fs'
import { basename, dirname, extname, join } from 'node:path'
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
  RouterError,
  routerFromFingerprintConfig,
  type ModelRouter,
  type Role,
} from '../llm.ts'
import { buildQueryText, cosineSimilarity, sanitizeQueryText } from './embedding.ts'
import { poolLimit } from './fusion.ts'
import { attachCardDetails, type KbEntry } from './local.ts'
import { kbSha256ForIndexCheck } from './release.ts'
import { sha256Hex } from '../util.ts'

/** Must match scripts/fingerprint/common.py::KB_TEXT_VERSION. */
export const EXPECTED_DOC_TEXT_VERSION = 'kbtext-v1'

export interface IndexEntry {
  kb_id: string
  model: string
  vector: number[]
}

export interface CachedIndex {
  path: string
  entries: IndexEntry[]
  dimension: number
}

export class IndexCache {
  private value?: CachedIndex

  get(path: string): CachedIndex | undefined {
    return this.value?.path === path ? this.value : undefined
  }

  set(index: CachedIndex): void {
    this.value = index
  }

  clear(): void {
    this.value = undefined
  }
}

export function parseIndexStr(raw: string, path: string): IndexEntry[] {
  const content = raw.startsWith('\uFEFF') ? raw.slice(1) : raw
  const entries: IndexEntry[] = []
  const seen = new Map<string, number>()
  let dimension: number | undefined
  const lines = content.split(/\r?\n/)
  for (let index = 0; index < lines.length; index += 1) {
    const lineNo = index + 1
    const line = (lines[index] ?? '').trim()
    if (!line) continue
    let parsed: Record<string, unknown>
    try {
      const value = JSON.parse(line) as unknown
      if (typeof value !== 'object' || value === null || Array.isArray(value)) throw new Error()
      parsed = value as Record<string, unknown>
    } catch {
      throw new Error(`索引第 ${lineNo} 行不是合法 JSONL（索引文件：${path}）`)
    }
    const kbId = typeof parsed.kb_id === 'string' ? parsed.kb_id.trim() : ''
    if (!kbId) throw new Error(`索引第 ${lineNo} 行字段 "kb_id" 为空`)
    if (seen.has(kbId)) {
      throw new Error(
        `索引第 ${lineNo} 行 kb_id "${kbId}" 重复（首次出现于第 ${seen.get(kbId)} 行）`,
      )
    }
    seen.set(kbId, lineNo)
    const model = typeof parsed.model === 'string' ? parsed.model.trim() : ''
    if (!model) throw new Error(`索引第 ${lineNo} 行缺少 model 字段`)
    if (!Array.isArray(parsed.vector) || parsed.vector.length === 0) {
      throw new Error(`索引第 ${lineNo} 行 vector 为空`)
    }
    const vector: number[] = []
    for (const value of parsed.vector) {
      if (typeof value !== 'number' || !Number.isFinite(value)) {
        throw new Error(`索引第 ${lineNo} 行 vector 包含非有限数值`)
      }
      const f32 = Math.fround(value)
      if (!Number.isFinite(f32)) {
        throw new Error(`索引第 ${lineNo} 行 vector 包含非有限数值`)
      }
      vector.push(f32)
    }
    if (dimension === undefined) dimension = vector.length
    else if (dimension !== vector.length) {
      throw new Error(
        `索引向量维度不一致（第 1 条为 ${dimension} 维，第 ${lineNo} 行为 ${vector.length} 维）`,
      )
    }
    entries.push({ kb_id: kbId, model, vector })
  }
  return entries
}

function loadIndexFromFile(path: string): IndexEntry[] {
  let bytes: Buffer
  try {
    bytes = readFileSync(path)
  } catch (error) {
    const err = error as NodeJS.ErrnoException
    if (err.code === 'ENOENT') {
      throw new Error(`索引文件不存在：${path}（local_model 指纹需要预计算索引）`)
    }
    throw new Error(`无法读取索引文件 ${path}：${(error as Error).message}`)
  }
  let text: string
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
  } catch {
    throw new Error(`索引文件不是有效的 UTF-8 文本：${path}`)
  }
  return parseIndexStr(text, path)
}

function metaPathFor(path: string): string {
  const ext = extname(path)
  const name = basename(path, ext)
  return join(dirname(path), `${name}.meta.json`)
}

function validateIndexMeta(
  config: FingerprintConfig,
  path: string,
  entries: IndexEntry[],
): void {
  const metaPath = metaPathFor(path)
  if (!existsSync(metaPath)) return
  let meta: Record<string, unknown>
  try {
    meta = JSON.parse(readFileSync(metaPath, 'utf8')) as Record<string, unknown>
  } catch (error) {
    throw new Error(`索引元数据 ${metaPath} 格式非法：${(error as Error).message}`)
  }
  if (typeof meta.index_sha256 === 'string') {
    let bytes: Buffer
    try {
      bytes = readFileSync(path)
    } catch (error) {
      throw new Error(`无法读取索引文件 ${path}：${(error as Error).message}`)
    }
    const actual = sha256Hex(bytes)
    if (actual !== meta.index_sha256) {
      throw new Error(`索引文件哈希与元数据不一致（元数据 ${meta.index_sha256}，实际 ${actual}）`)
    }
  }
  if (typeof meta.count === 'number' && meta.count !== entries.length) {
    throw new Error(`索引条目数量与元数据不一致（元数据 ${meta.count}，实际 ${entries.length}）`)
  }
  if (typeof meta.doc_text_version === 'string' && meta.doc_text_version !== EXPECTED_DOC_TEXT_VERSION) {
    throw new Error(
      `索引文本表示版本不一致（索引 ${meta.doc_text_version}，插件要求 ${EXPECTED_DOC_TEXT_VERSION}；请重新构建索引）`,
    )
  }
  if (meta.max_length !== undefined && (typeof meta.max_length !== 'number' || meta.max_length <= 0)) {
    throw new Error(`索引元数据 max_length 非法：${String(meta.max_length)}`)
  }
  if (typeof meta.kb_sha256 === 'string') {
    const actual = kbSha256ForIndexCheck(config)
    if (actual && actual !== meta.kb_sha256) {
      throw new Error(`索引与当前知识库版本不一致（索引记录 ${meta.kb_sha256}，当前 ${actual}）`)
    }
  }
}

export function cachedIndex(config: FingerprintConfig, cache: IndexCache): CachedIndex {
  const path = config.index_path
  if (!path) throw new Error('本地模型指纹缺少 index_path 配置')
  const existing = cache.get(path)
  if (existing) return existing
  const entries = loadIndexFromFile(path)
  validateIndexMeta(config, path, entries)
  const index: CachedIndex = {
    path,
    entries,
    dimension: entries[0]?.vector.length ?? 0,
  }
  cache.set(index)
  return index
}

export function buildLocalModelQueryText(input: FingerprintInput, policy: SharePolicy): string {
  const localInput: FingerprintInput = { ...input, share_allowed: true }
  return buildQueryText(localInput, policy)
}

export function validateModelMatches(entries: IndexEntry[], model: string): void {
  for (const entry of entries) {
    if (entry.model !== model) {
      throw new Error(
        `索引模型不匹配（kb_id=${entry.kb_id} 的向量模型为 ${entry.model}，当前模型为 ${model}）`,
      )
    }
  }
}

function failure(status: ModuleStatus, backend: string, error: string): FingerprintResult {
  return { status, candidates: [], backend, error, duration_ms: 0, external_calls: 0 }
}

function mapEmbeddingError(error: RouterError, backend: string): FingerprintResult {
  const usage = error.usage
  let status: ModuleStatus = 'error'
  let message: string
  switch (error.kind) {
    case 'unconfigured':
      status = 'unconfigured'
      message = `本地模型指纹未配置嵌入模型：${error.message}`
      break
    case 'invalid_url':
      message = '嵌入服务配置无效：base_url 无效'
      break
    case 'timeout':
      status = 'timeout'
      message = `嵌入服务请求超时（${error.timeoutSecs ?? '?'} 秒）`
      break
    case 'connect':
      message = '无法连接嵌入服务（网络错误）'
      break
    case 'http':
      message = `嵌入服务返回错误状态 HTTP ${error.status ?? '?'}`
      break
    case 'invalid_response':
      message = error.message
      break
    default:
      message = '嵌入服务请求失败（网络错误）'
  }
  const result = failure(status, backend, message)
  result.usage = usage
  result.external_calls = !['unconfigured', 'invalid_url'].includes(error.kind) ? 1 : 0
  return result
}

function routerMatchesEmbedding(router: ModelRouter, config: FingerprintConfig): boolean {
  let target
  try {
    target = router.resolveRole('embedding')
  } catch {
    return false
  }
  const member = target.members[0]
  if (!member) return false
  const sameModel = member.model.model.trim() === (config.model ?? '').trim()
  const sameBase =
    member.provider.base_url.trim().replace(/\/+$/, '') ===
    (config.base_url ?? '').trim().replace(/\/+$/, '')
  return sameModel && sameBase
}

async function matchLocalModelQuery(
  config: FingerprintConfig,
  router: ModelRouter | undefined,
  entries: KbEntry[],
  queryText: string,
  materialVersionId: string | undefined,
  cache: IndexCache,
): Promise<FingerprintResult> {
  const effectiveModel = (config.model ?? '').trim()
  const backend = effectiveModel ? `local-model:${effectiveModel}` : 'local-model:unconfigured'
  const baseUrl = (config.base_url ?? '').trim()
  if (!baseUrl) {
    return failure('unconfigured', backend, '本地模型指纹未配置嵌入服务：缺少 base_url')
  }
  if (!effectiveModel) {
    return failure('unconfigured', backend, '本地模型指纹未配置嵌入服务：缺少 model')
  }
  if (!queryText.trim()) {
    return { status: 'no_match', candidates: [], backend, duration_ms: 0, external_calls: 0 }
  }
  let index: CachedIndex
  try {
    index = cachedIndex(config, cache)
  } catch (error) {
    return failure('error', backend, `无法加载本地模型指纹索引：${(error as Error).message}`)
  }
  try {
    validateModelMatches(index.entries, effectiveModel)
  } catch (error) {
    return failure('error', backend, (error as Error).message)
  }
  const kbById = new Map(entries.map(entry => [entry.id, entry]))
  for (const item of index.entries) {
    if (!kbById.has(item.kb_id)) {
      return failure(
        'error',
        backend,
        `索引引用了不存在的知识库条目：${item.kb_id}（kb_path：${config.kb_path}）`,
      )
    }
  }
  if (index.entries.length === 0) {
    return { status: 'no_match', candidates: [], backend, duration_ms: 0, external_calls: 0 }
  }
  const effectiveRouter = router && routerMatchesEmbedding(router, config)
    ? router
    : routerFromFingerprintConfig({
        ...config,
        base_url: baseUrl,
        model: effectiveModel,
      })
  let result
  try {
    result = await effectiveRouter.embeddings('embedding' as Role, [queryText])
  } catch (error) {
    if (error instanceof RouterError) return mapEmbeddingError(error, backend)
    return failure('error', backend, error instanceof Error ? error.message : String(error))
  }
  const vector = result.vectors[0]
  const usage: ModelUsage = result.usage
  if (!vector) {
    const failureResult = failure('error', backend, '嵌入服务响应格式错误：缺少查询向量')
    failureResult.usage = usage
    failureResult.external_calls = 1
    return failureResult
  }
  if (vector.length !== index.dimension) {
    const failureResult = failure(
      'error',
      backend,
      `本地模型指纹查询向量与索引维度不一致（查询 ${vector.length} 维，索引 ${index.dimension} 维）`,
    )
    failureResult.usage = usage
    failureResult.external_calls = 1
    return failureResult
  }
  const candidates: FingerprintCandidate[] = []
  for (const item of index.entries) {
    const kbEntry = kbById.get(item.kb_id)
    if (!kbEntry) continue
    const score = cosineSimilarity(vector, item.vector)
    if (score + 1e-12 < config.min_score) continue
    const candidate: FingerprintCandidate = attachCardDetails({
      kb_id: kbEntry.id,
      title: kbEntry.title,
      score,
      source: kbEntry.source,
      excerpt: kbEntry.excerpt,
      matched_fields: ['local-model'],
    }, kbEntry)
    if (materialVersionId !== undefined) candidate.material_version_id = materialVersionId
    if (kbEntry.identity) candidate.kb_ref = kbEntry.identity
    candidates.push(candidate)
  }
  candidates.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  const finalCandidates = candidates.slice(0, poolLimit(config))
  return {
    status: finalCandidates.length ? 'ok' : 'no_match',
    candidates: finalCandidates,
    backend,
    duration_ms: 0,
    usage,
    external_calls: 1,
  }
}

export async function matchLocalModel(
  config: FingerprintConfig,
  router: ModelRouter | undefined,
  entries: KbEntry[],
  input: FingerprintInput,
  policy: SharePolicy,
  cache: IndexCache,
): Promise<FingerprintResult> {
  return matchLocalModelQuery(
    config,
    router,
    entries,
    buildLocalModelQueryText(input, policy),
    input.material_id,
    cache,
  )
}

export async function matchLocalModelText(
  config: FingerprintConfig,
  router: ModelRouter | undefined,
  entries: KbEntry[],
  text: string,
  policy: SharePolicy,
  cache: IndexCache,
): Promise<FingerprintResult> {
  return matchLocalModelQuery(
    config,
    router,
    entries,
    sanitizeQueryText(policy, text),
    undefined,
    cache,
  )
}
