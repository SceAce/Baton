import { existsSync, readFileSync, statSync } from 'node:fs'
import { dirname, isAbsolute, join, normalize, relative } from 'node:path'
import type {
  FingerprintConfig,
  KbLoadStatus,
  KbReferenceContent,
  KbReferenceResolution,
  KbReferenceView,
} from '../types.ts'
import { canonicalJson, nowRfc3339, sha256Hex } from '../util.ts'

export const KB_STATE_NOT_LOADED = 'not_loaded'
export const KB_STATE_LEGACY_FILE = 'legacy_file'
export const KB_STATE_LEGACY_EMBEDDED = 'legacy_embedded'
export const KB_STATE_RELEASE = 'release'
export const KB_STATE_ERROR = 'error'

export interface KbReleaseFile {
  path: string
  sha256: string
  bytes: number
}

export interface KbReleaseManifest {
  release_id: string
  catalog_id: string
  kb_file: string
  kb_sha256: string
  entries_count: number
  policy_version: string
  created_at: string
  external_share_allowed: boolean
  previous_release_id?: string
  manifest_sha256?: string
  files: KbReleaseFile[]
}

interface KbPolicy {
  policy_version?: string
  revoked_ids: string[]
  external_share_allowed?: boolean
}

interface SourceMeta {
  revoked_ids: Set<string>
  expected_entries?: number
  catalog_id?: string
  release_id?: string
}

export interface ResolvedSource {
  status: KbLoadStatus
  revokedIds: Set<string>
  expectedEntries?: number
  text?: string
  embedded: boolean
  manifest?: KbReleaseManifest
  manifestDir?: string
  approval?: { approved_by?: string; approved_scope?: string }
}

function expectedValue(config: FingerprintConfig): { kb_path: string; kb_share_allowed: boolean } {
  return { kb_path: config.kb_path, kb_share_allowed: config.kb_share_allowed }
}

export function notLoaded(config: FingerprintConfig): KbLoadStatus {
  return {
    state: 'not_loaded',
    configured_path: config.kb_path,
    external_share_allowed: false,
    revoked_count: 0,
    expected: expectedValue(config),
  }
}

function failedStatus(config: FingerprintConfig, error: string): KbLoadStatus {
  return {
    state: 'error',
    configured_path: config.kb_path,
    external_share_allowed: false,
    revoked_count: 0,
    error,
    expected: expectedValue(config),
  }
}

function decodeUtf8(bytes: Buffer): string {
  const decoder = new TextDecoder('utf-8', { fatal: true })
  return decoder.decode(bytes)
}

function normalizeRelative(raw: string): string {
  if (!raw || isAbsolute(raw)) throw new Error(`发布包路径必须为相对路径：${raw}`)
  const parts = raw.split(/[\\/]+/)
  const out: string[] = []
  for (const part of parts) {
    if (part === '' || part === '.') continue
    if (part === '..') throw new Error(`发布包路径必须为相对路径：${raw}`)
    out.push(part)
  }
  if (out.length === 0) throw new Error('发布包路径不能为空')
  return out.join('/')
}

export function manifestCanonicalHash(manifest: KbReleaseManifest): string {
  const copy: Record<string, unknown> = {
    release_id: manifest.release_id,
    catalog_id: manifest.catalog_id,
    kb_file: manifest.kb_file,
    kb_sha256: manifest.kb_sha256,
    entries_count: manifest.entries_count,
    policy_version: manifest.policy_version,
    created_at: manifest.created_at,
    external_share_allowed: manifest.external_share_allowed,
    files: manifest.files,
  }
  if (manifest.previous_release_id !== undefined) {
    copy.previous_release_id = manifest.previous_release_id
  }
  return sha256Hex(canonicalJson(copy))
}

export function readManifest(path: string): KbReleaseManifest {
  let raw: string
  try {
    raw = readFileSync(path, 'utf8')
  } catch (error) {
    throw new Error(`无法读取发布清单 ${path}：${(error as Error).message}`)
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(raw)
  } catch (error) {
    throw new Error(`发布清单 ${path} 格式非法：${(error as Error).message}`)
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new Error(`发布清单 ${path} 格式非法：必须是 JSON 对象`)
  }
  const record = parsed as Record<string, unknown>
  if (typeof record.entries_count !== 'number' || !Number.isInteger(record.entries_count) || record.entries_count < 0) {
    throw new Error(`发布清单 ${path} 格式非法：缺少或非法 entries_count`)
  }
  if (typeof record.created_at !== 'string') {
    throw new Error(`发布清单 ${path} 格式非法：缺少 created_at`)
  }
  const manifest: KbReleaseManifest = {
    release_id: typeof record.release_id === 'string' ? record.release_id : '',
    catalog_id: typeof record.catalog_id === 'string' ? record.catalog_id : '',
    kb_file: typeof record.kb_file === 'string' ? record.kb_file : '',
    kb_sha256: typeof record.kb_sha256 === 'string' ? record.kb_sha256 : '',
    entries_count: typeof record.entries_count === 'number' ? record.entries_count : 0,
    policy_version: typeof record.policy_version === 'string' ? record.policy_version : '',
    created_at: typeof record.created_at === 'string' ? record.created_at : '',
    external_share_allowed: record.external_share_allowed === true,
    previous_release_id:
      typeof record.previous_release_id === 'string' ? record.previous_release_id : undefined,
    manifest_sha256:
      typeof record.manifest_sha256 === 'string' ? record.manifest_sha256 : undefined,
    files: Array.isArray(record.files)
      ? record.files
          .filter((item): item is Record<string, unknown> => typeof item === 'object' && item !== null)
          .map(item => ({
            path: typeof item.path === 'string' ? item.path : '',
            sha256: typeof item.sha256 === 'string' ? item.sha256 : '',
            bytes: typeof item.bytes === 'number' ? item.bytes : 0,
          }))
      : [],
  }
  if (
    !manifest.release_id.trim() ||
    !manifest.catalog_id.trim() ||
    !manifest.kb_file.trim() ||
    !manifest.kb_sha256.trim() ||
    !manifest.policy_version.trim()
  ) {
    throw new Error(
      '发布清单缺少必要字段（release_id/catalog_id/kb_file/kb_sha256/policy_version）',
    )
  }
  if (manifest.manifest_sha256) {
    const computed = manifestCanonicalHash(manifest)
    if (manifest.manifest_sha256 !== computed) {
      throw new Error('发布清单 manifest_sha256 自校验失败')
    }
  }
  return manifest
}

function releaseManifestPath(path: string): string | null {
  let info
  try {
    info = statSync(path)
  } catch {
    return null
  }
  if (info.isDirectory()) {
    const current = join(path, 'CURRENT')
    if (existsSync(current)) {
      let pointer: { release_id?: unknown; manifest_sha256?: unknown }
      try {
        pointer = JSON.parse(readFileSync(current, 'utf8'))
      } catch {
        throw new Error('CURRENT 必须是包含 release_id 与 manifest_sha256 的 JSON')
      }
      const releaseId = typeof pointer.release_id === 'string' ? pointer.release_id : ''
      const manifestSha = typeof pointer.manifest_sha256 === 'string' ? pointer.manifest_sha256 : ''
      if (!releaseId.trim() || releaseId.includes('/') || releaseId.includes('\\')) {
        throw new Error('CURRENT.release_id 非法')
      }
      if (!manifestSha) {
        throw new Error('CURRENT.manifest_sha256 必须是非空字符串')
      }
      const direct = join(path, releaseId, 'manifest.json')
      const nested = join(path, 'releases', releaseId, 'manifest.json')
      const candidate = existsSync(direct) ? direct : nested
      const manifest = readManifest(candidate)
      const hash = manifestCanonicalHash(manifest)
      if (manifest.manifest_sha256 && manifest.manifest_sha256 !== hash) {
        throw new Error('manifest_sha256 与清单正文不一致')
      }
      if (hash !== manifestSha) {
        throw new Error('CURRENT.manifest_sha256 与清单不一致')
      }
      return candidate
    }
    if (existsSync(join(path, 'manifest.json'))) return join(path, 'manifest.json')
    return null
  }
  if (info.isFile()) {
    const lower = path.toLowerCase()
    if (lower.endsWith('/manifest.json') || lower.endsWith('\\manifest.json') || lower.endsWith('.json')) {
      // Malformed manifests must not silently fall back to a JSONL read.
      readManifest(path)
      return path
    }
  }
  return null
}

export interface ReleaseApproval {
  release_id: string
  manifest_sha256: string
  approved_by: string
  approved_scope: string
}

function validateApproval(
  manifestDir: string,
  manifest: KbReleaseManifest,
  manifestHash: string,
): ReleaseApproval {
  const approvalPath = join(manifestDir, 'APPROVED.json')
  if (!existsSync(approvalPath)) throw new Error('发布包未获批准：缺少 APPROVED.json')
  let approval: ReleaseApproval
  try {
    const raw = readFileSync(approvalPath, 'utf8')
    const parsed = JSON.parse(raw) as Record<string, unknown>
    approval = {
      release_id: typeof parsed.release_id === 'string' ? parsed.release_id : '',
      manifest_sha256: typeof parsed.manifest_sha256 === 'string' ? parsed.manifest_sha256 : '',
      approved_by: typeof parsed.approved_by === 'string' ? parsed.approved_by : '',
      approved_scope: typeof parsed.approved_scope === 'string' ? parsed.approved_scope : '',
    }
  } catch (error) {
    if (error instanceof Error && error.message.includes('缺少 APPROVED.json')) throw error
    throw new Error(`APPROVED.json 格式非法：${(error as Error).message}`)
  }
  if (
    approval.release_id !== manifest.release_id ||
    approval.manifest_sha256 !== manifestHash ||
    !approval.approved_by.trim()
  ) {
    throw new Error('APPROVED.json 与发布清单不一致或缺少批准人')
  }
  const scope = approval.approved_scope.trim()
  if (scope !== 'local_reference' && !scope.split(/[, ;]+/).some(part => part === 'local_reference')) {
    throw new Error('APPROVED.json 未批准本地参考用途（approved_scope 需包含 local_reference）')
  }
  return approval
}

function findPolicy(manifestDir: string, manifest: KbReleaseManifest): KbPolicy {
  const candidates = [
    join(manifestDir, 'policy.json'),
    join(dirname(manifestDir), 'policy.json'),
    join(dirname(dirname(manifestDir)), 'policy.json'),
  ]
  for (const candidate of candidates) {
    if (!existsSync(candidate)) continue
    try {
      const parsed = JSON.parse(readFileSync(candidate, 'utf8')) as Record<string, unknown>
      return {
        policy_version: typeof parsed.policy_version === 'string' ? parsed.policy_version : undefined,
        revoked_ids: Array.isArray(parsed.revoked_ids)
          ? parsed.revoked_ids.filter((item): item is string => typeof item === 'string')
          : [],
        external_share_allowed:
          typeof parsed.external_share_allowed === 'boolean'
            ? parsed.external_share_allowed
            : undefined,
      }
    } catch {
      // Ignore malformed policy candidates; keep searching.
    }
  }
  return {
    policy_version: manifest.policy_version,
    revoked_ids: [],
    external_share_allowed: undefined,
  }
}

export function allowsEmbeddedFallback(config: FingerprintConfig): boolean {
  const normalized = normalize(config.kb_path)
  if (normalized === normalize('data/knowledge.jsonl')) return true
  if (config.base_dir) {
    return (
      normalize(config.kb_path) === normalize(join(config.base_dir, 'data', 'knowledge.jsonl'))
    )
  }
  return false
}

export function embeddedKbText(): string {
  const asset = new URL('../../assets/knowledge.jsonl', import.meta.url)
  return readFileSync(asset, 'utf8')
}

/** Resolve and validate the configured KB source (filesystem only; no network). */
export function resolveSource(config: FingerprintConfig): ResolvedSource | { error: KbLoadStatus } {
  const configuredPath = config.kb_path
  let manifestPath: string | null
  try {
    manifestPath = releaseManifestPath(config.kb_path)
  } catch (error) {
    return { error: failedStatus(config, (error as Error).message) }
  }
  if (manifestPath) {
    try {
      const manifest = readManifest(manifestPath)
      const manifestHash = manifestCanonicalHash(manifest)
      const manifestDir = dirname(manifestPath)
      const approval = validateApproval(manifestDir, manifest, manifestHash)
      const relativeKb = normalizeRelative(manifest.kb_file)
      const kbPath = join(manifestDir, relativeKb)
      let bytes: Buffer
      try {
        bytes = readFileSync(kbPath)
      } catch (error) {
        return {
          error: failedStatus(config, `无法读取发布知识库 ${kbPath}：${(error as Error).message}`),
        }
      }
      const actualSha = sha256Hex(bytes)
      if (actualSha !== manifest.kb_sha256) {
        return {
          error: failedStatus(
            config,
            `发布知识库哈希不一致：清单 ${manifest.kb_sha256}，实际 ${actualSha}`,
          ),
        }
      }
      for (const file of manifest.files) {
        let rel: string
        try {
          rel = normalizeRelative(file.path)
        } catch (error) {
          return { error: failedStatus(config, (error as Error).message) }
        }
        const filePath = join(manifestDir, rel)
        let fileBytes: Buffer
        try {
          fileBytes = readFileSync(filePath)
        } catch (error) {
          return {
            error: failedStatus(config, `发布包成员缺失 ${filePath}：${(error as Error).message}`),
          }
        }
        if (sha256Hex(fileBytes) !== file.sha256) {
          return { error: failedStatus(config, `发布包成员哈希不一致：${file.path}`) }
        }
      }
      const policy = findPolicy(manifestDir, manifest)
      const revokedIds = new Set(policy.revoked_ids)
      const policyVersion = policy.policy_version ?? manifest.policy_version
      const externalShareAllowed =
        config.kb_share_allowed &&
        manifest.external_share_allowed &&
        (policy.external_share_allowed ?? true)
      let text: string
      try {
        text = decodeUtf8(bytes)
      } catch {
        return { error: failedStatus(config, '发布知识库不是有效的 UTF-8 文本') }
      }
      return {
        status: {
          state: 'release',
          configured_path: configuredPath,
          actual_path: kbPath,
          catalog_id: manifest.catalog_id,
          release_id: manifest.release_id,
          policy_version: policyVersion,
          kb_sha256: manifest.kb_sha256,
          external_share_allowed: externalShareAllowed,
          revoked_count: revokedIds.size,
          expected: expectedValue(config),
        },
        revokedIds,
        expectedEntries: manifest.entries_count,
        text,
        embedded: false,
        manifest,
        manifestDir,
        approval,
      }
    } catch (error) {
      return { error: failedStatus(config, (error as Error).message) }
    }
  }

  try {
    const bytes = readFileSync(config.kb_path)
    const text = decodeUtf8(bytes)
    return {
      status: {
        state: 'legacy_file',
        configured_path: configuredPath,
        actual_path: config.kb_path,
        kb_sha256: sha256Hex(bytes),
        external_share_allowed: config.kb_share_allowed,
        revoked_count: 0,
        expected: expectedValue(config),
      },
      revokedIds: new Set(),
      text,
      embedded: false,
    }
  } catch (error) {
    const err = error as NodeJS.ErrnoException
    if (err.code === 'ENOENT') {
      if (allowsEmbeddedFallback(config)) {
        return {
          status: {
            state: 'legacy_embedded',
            configured_path: configuredPath,
            actual_path: '<embedded:data/knowledge.jsonl>',
            external_share_allowed: config.kb_share_allowed,
            revoked_count: 0,
            expected: expectedValue(config),
          },
          revokedIds: new Set(),
          embedded: true,
        }
      }
      return { error: failedStatus(config, `知识库文件不存在：${config.kb_path}`) }
    }
    if (err instanceof TypeError || (error as Error).name === 'TypeError') {
      return {
        error: failedStatus(config, `知识库文件不是有效的 UTF-8 文本：${config.kb_path}`),
      }
    }
    return {
      error: failedStatus(config, `无法读取知识库文件 ${config.kb_path}：${(error as Error).message}`),
    }
  }
}

export function readKbText(
  config: FingerprintConfig,
): { text: string; meta: SourceMeta } {
  const resolved = resolveSource(config)
  if ('error' in resolved) {
    throw new Error(resolved.error.error ?? '知识库来源解析失败')
  }
  return {
    text: resolved.embedded ? embeddedKbText() : (resolved.text ?? ''),
    meta: {
      revoked_ids: resolved.revokedIds,
      expected_entries: resolved.expectedEntries,
      catalog_id: resolved.status.catalog_id,
      release_id: resolved.status.release_id,
    },
  }
}

export function loadedStatus(
  config: FingerprintConfig,
  entries: number,
  error?: string,
): KbLoadStatus {
  const resolved = resolveSource(config)
  if ('error' in resolved) {
    const status = { ...resolved.error, loaded_at: nowRfc3339() }
    if (!status.error && error) status.error = error
    return status
  }
  const status: KbLoadStatus = { ...resolved.status, loaded_at: nowRfc3339() }
  if (error) {
    status.state = 'error'
    delete status.entries
    status.error = error
  } else {
    status.entries = entries
  }
  return status
}

export function kbSha256ForIndexCheck(config: FingerprintConfig): string | undefined {
  const resolved = resolveSource(config)
  if ('error' in resolved) {
    throw new Error(resolved.error.error ?? '知识库来源无效')
  }
  return resolved.status.kb_sha256
}

export function outboundAllowed(config: FingerprintConfig): boolean {
  const resolved = resolveSource(config)
  if ('error' in resolved) {
    throw new Error(resolved.error.error ?? '知识库来源无效')
  }
  return resolved.status.external_share_allowed
}

export function kbStatus(config: FingerprintConfig): KbLoadStatus {
  const resolved = resolveSource(config)
  if ('error' in resolved) return resolved.error
  return resolved.status
}

function archiveReleaseDir(config: FingerprintConfig, releaseId: string): string | undefined {
  if (!releaseId || releaseId === 'legacy_unresolved' || releaseId.includes('/')) return undefined
  const path = config.kb_path
  const roots: string[] = []
  try {
    if (statSync(path).isDirectory()) roots.push(path)
  } catch {
    // ignore; fall through to parent roots
  }
  if (roots.length === 0) {
    roots.push(dirname(path))
    roots.push(dirname(dirname(path)))
    roots.push(dirname(dirname(dirname(path))))
  }
  for (const root of roots) {
    const direct = join(root, releaseId)
    if (existsSync(join(direct, 'manifest.json'))) return direct
    const nested = join(root, 'releases', releaseId)
    if (existsSync(join(nested, 'manifest.json'))) return nested
  }
  return undefined
}

function currentPolicyRevokedIds(config: FingerprintConfig): Set<string> {
  const candidates: string[] = []
  try {
    if (statSync(config.kb_path).isDirectory()) {
      candidates.push(join(config.kb_path, 'policy.json'))
    } else {
      const parent = dirname(config.kb_path)
      candidates.push(join(parent, 'policy.json'))
      candidates.push(join(dirname(parent), 'policy.json'))
    }
  } catch {
    const parent = dirname(config.kb_path)
    candidates.push(join(parent, 'policy.json'))
    candidates.push(join(dirname(parent), 'policy.json'))
  }
  for (const path of candidates) {
    if (!existsSync(path)) continue
    try {
      const parsed = JSON.parse(readFileSync(path, 'utf8')) as Record<string, unknown>
      if (Array.isArray(parsed.revoked_ids)) {
        return new Set(parsed.revoked_ids.filter((item): item is string => typeof item === 'string'))
      }
    } catch {
      // ignore malformed policy candidate
    }
  }
  return new Set()
}

function isReferenceRevoked(revoked: Set<string>, kbId: string, revision?: number): boolean {
  if (revoked.has(kbId)) return true
  if (revision !== undefined) {
    if (revoked.has(`${kbId}@${revision}`) || revoked.has(`${kbId}@r${revision}`)) return true
  }
  return false
}

export interface ParsedKbEntryForRelease {
  id: string
  title: string
  summary: string
  source: string
  excerpt: string
  keywords: string[]
}

function parseArchivedEntries(text: string): ParsedKbEntryForRelease[] {
  const out: ParsedKbEntryForRelease[] = []
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim()
    if (!trimmed) continue
    let parsed: Record<string, unknown>
    try {
      parsed = JSON.parse(trimmed) as Record<string, unknown>
    } catch {
      throw new Error('归档知识库 JSONL 格式非法')
    }
    const keywords = Array.isArray(parsed.keywords)
      ? parsed.keywords.filter((item): item is string => typeof item === 'string')
      : []
    out.push({
      id: typeof parsed.id === 'string' ? parsed.id.trim() : '',
      title: typeof parsed.title === 'string' ? parsed.title.trim() : '',
      summary: typeof parsed.summary === 'string' ? parsed.summary.trim() : '',
      source: typeof parsed.source === 'string' ? parsed.source.trim() : '',
      excerpt:
        typeof parsed.excerpt === 'string' && parsed.excerpt.trim()
          ? parsed.excerpt.trim()
          : typeof parsed.summary === 'string'
            ? parsed.summary.trim()
            : '',
      keywords,
    })
  }
  return out
}

function resolveArchivedEntry(
  config: FingerprintConfig,
  releaseId: string,
  kbId: string,
): ParsedKbEntryForRelease | undefined {
  const dir = archiveReleaseDir(config, releaseId)
  if (!dir) return undefined
  const manifest = readManifest(join(dir, 'manifest.json'))
  const manifestHash = manifestCanonicalHash(manifest)
  if (manifest.release_id !== releaseId) {
    throw new Error('归档发布目录与引用 release_id 不一致')
  }
  validateApproval(dir, manifest, manifestHash)
  const kbPath = join(dir, manifest.kb_file)
  let bytes: Buffer
  try {
    bytes = readFileSync(kbPath)
  } catch (error) {
    throw new Error(`无法读取归档知识库 ${kbPath}：${(error as Error).message}`)
  }
  if (sha256Hex(bytes) !== manifest.kb_sha256) {
    throw new Error('归档知识库哈希与清单不一致')
  }
  let text: string
  try {
    text = decodeUtf8(bytes)
  } catch {
    throw new Error('归档知识库不是 UTF-8')
  }
  const entries = parseArchivedEntries(text)
  return entries.find(entry => entry.id === kbId)
}

/** Resolve a fixed KB reference without substituting the current release. */
export function resolveReference(
  config: FingerprintConfig,
  reference: KbReferenceView,
  authorized: boolean,
): KbReferenceResolution {
  if (!authorized) {
    return {
      ref_id: reference.ref_id,
      status: 'forbidden',
      content: undefined,
      note: '无权读取该 KB 引用',
    }
  }
  const makeContent = (entry: ParsedKbEntryForRelease): KbReferenceContent => ({
    title: entry.title,
    summary: entry.summary,
    excerpt: entry.excerpt,
    source: entry.source,
    keywords: entry.keywords,
  })
  const verifiedExcerpt =
    reference.display_excerpt &&
    (reference.display_excerpt_sha256
      ? sha256Hex(Buffer.from(reference.display_excerpt, 'utf8')) ===
        reference.display_excerpt_sha256
      : true)
      ? reference.display_excerpt
      : undefined
  const excerptContent = (): KbReferenceContent | undefined =>
    verifiedExcerpt ? { excerpt: verifiedExcerpt, keywords: [] } : undefined

  const revoked = currentPolicyRevokedIds(config)
  const legacy = reference.legacy_unresolved === true
  const referenceRevoked =
    legacy || reference.kb_revision <= 0
      ? revoked.has(reference.kb_id)
      : isReferenceRevoked(revoked, reference.kb_id, reference.kb_revision)
  if (referenceRevoked) {
    let content: KbReferenceContent | undefined
    if (legacy) {
      content = excerptContent()
    } else {
      try {
        const entry = resolveArchivedEntry(config, reference.release_id, reference.kb_id)
        content = entry ? makeContent(entry) : excerptContent()
      } catch {
        content = excerptContent()
      }
    }
    return {
      ref_id: reference.ref_id,
      status: 'withdrawn',
      kb_id: reference.kb_id,
      release_id: legacy ? undefined : reference.release_id,
      revision: legacy ? undefined : reference.kb_revision,
      content,
      note: '该来源已被当前策略撤回；仅在当前授权范围内按审计显示',
    }
  }
  if (legacy || reference.release_id === 'legacy_unresolved' || reference.kb_revision <= 0) {
    return {
      ref_id: reference.ref_id,
      status: 'legacy_unresolved',
      kb_id: reference.kb_id,
      content: excerptContent(),
      note: '历史 KB 版本未知，仅保留当时摘录；不映射到当前版本',
    }
  }
  try {
    const entry = resolveArchivedEntry(config, reference.release_id, reference.kb_id)
    if (entry) {
      return {
        ref_id: reference.ref_id,
        status: 'available',
        kb_id: reference.kb_id,
        release_id: reference.release_id,
        revision: reference.kb_revision,
        content: makeContent(entry),
      }
    }
    if (verifiedExcerpt) {
      return {
        ref_id: reference.ref_id,
        status: 'excerpt_only',
        kb_id: reference.kb_id,
        release_id: reference.release_id,
        revision: reference.kb_revision,
        content: excerptContent(),
        note: '原始版本已不可用，仅显示当时保存的摘录；不回退到当前版本',
      }
    }
    return {
      ref_id: reference.ref_id,
      status: 'missing',
      kb_id: reference.kb_id,
      release_id: reference.release_id,
      revision: reference.kb_revision,
      note: '原始版本缺失；不回退到当前版本',
    }
  } catch (error) {
    if (verifiedExcerpt) {
      return {
        ref_id: reference.ref_id,
        status: 'excerpt_only',
        kb_id: reference.kb_id,
        release_id: reference.release_id,
        revision: reference.kb_revision,
        content: excerptContent(),
        note: `归档版本校验失败，仅显示当时摘录：${(error as Error).message}`,
      }
    }
    return {
      ref_id: reference.ref_id,
      status: 'missing',
      kb_id: reference.kb_id,
      release_id: reference.release_id,
      revision: reference.kb_revision,
      note: `归档版本不可用：${(error as Error).message}`,
    }
  }
}

export { relative as _relative }
