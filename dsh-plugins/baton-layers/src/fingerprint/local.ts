import type {
  FingerprintCandidate,
  FingerprintConfig,
  FingerprintIdentity,
  FingerprintInput,
  FingerprintResult,
  ModuleStatus,
} from '../types.ts'
import { readKbText } from './release.ts'

export interface KbEntry {
  id: string
  title: string
  summary: string
  source: string
  keywords: string[]
  excerpt: string
  normalized_keywords: string[]
  // Optional v2 card details; legacy KB entries simply omit them.
  when?: string
  highlights: string[]
  steps: string[]
  verify: string[]
  pitfalls: string[]
  negative_result_checks: string[]
  commands: string[]
  trap_tags: string[]
  difficulty?: string
  tech_kind?: string
  evidence_wp: string[]
  review_status?: string
  identity?: FingerprintIdentity
}

interface RawKbMeta {
  catalog_id?: unknown
  release_id?: unknown
  revision?: unknown
  content_sha256?: unknown
}

function optionalStringArray(value: unknown, maxItems = 8, maxChars = 240): string[] {
  if (!Array.isArray(value)) return []
  const out: string[] = []
  for (const item of value) {
    if (typeof item !== 'string') continue
    const trimmed = item.trim()
    if (!trimmed) continue
    const clipped = trimmed.length > maxChars ? `${trimmed.slice(0, maxChars - 1)}…` : trimmed
    out.push(clipped)
    if (out.length >= maxItems) break
  }
  return out
}

function optionalString(value: unknown, maxChars = 240): string | undefined {
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  if (!trimmed) return undefined
  return trimmed.length > maxChars ? `${trimmed.slice(0, maxChars - 1)}…` : trimmed
}

/** Parse and strictly validate JSONL KB text (port of local.rs::parse_kb_str). */
export function parseKbStr(raw: string): KbEntry[] {
  const content = raw.startsWith('\uFEFF') ? raw.slice(1) : raw
  const entries: KbEntry[] = []
  const seenIds = new Set<string>()
  const lines = content.split(/\r?\n/)
  for (let index = 0; index < lines.length; index += 1) {
    const lineNo = index + 1
    const line = (lines[index] ?? '').trim()
    if (!line) continue
    let parsed: Record<string, unknown>
    try {
      const value = JSON.parse(line) as unknown
      if (typeof value !== 'object' || value === null || Array.isArray(value)) {
        throw new Error('not an object')
      }
      parsed = value as Record<string, unknown>
    } catch (error) {
      throw new Error(`知识库第 ${lineNo} 行不是合法 JSONL：${(error as Error).message}`)
    }
    const id = typeof parsed.id === 'string' ? parsed.id.trim() : ''
    if (!id) throw new Error(`知识库第 ${lineNo} 行字段 "id" 为空`)
    if (seenIds.has(id)) throw new Error(`知识库第 ${lineNo} 行 id "${id}" 重复`)
    seenIds.add(id)
    const title = typeof parsed.title === 'string' ? parsed.title.trim() : ''
    if (!title) throw new Error(`知识库第 ${lineNo} 行字段 "title" 为空`)
    const source = typeof parsed.source === 'string' ? parsed.source.trim() : ''
    if (!source) throw new Error(`知识库第 ${lineNo} 行字段 "source" 为空`)
    const summary = typeof parsed.summary === 'string' ? parsed.summary.trim() : ''
    const excerptRaw = typeof parsed.excerpt === 'string' ? parsed.excerpt.trim() : ''
    const excerpt = excerptRaw || summary
    if (!excerpt) {
      throw new Error(`知识库第 ${lineNo} 行缺少摘要/摘录内容（summary 与 excerpt 不能同时为空）`)
    }
    if (!Array.isArray(parsed.keywords)) {
      throw new Error(`知识库第 ${lineNo} 行 keywords 必须是数组`)
    }
    const keywords: string[] = []
    for (const item of parsed.keywords) {
      if (typeof item !== 'string') {
        throw new Error(`知识库第 ${lineNo} 行包含非字符串关键词`)
      }
      const keyword = item.trim()
      if (!keyword) throw new Error(`知识库第 ${lineNo} 行包含空关键词`)
      if (!keywords.some(existing => existing.toLowerCase() === keyword.toLowerCase())) {
        keywords.push(keyword)
      }
    }
    if (keywords.length === 0) {
      throw new Error(`知识库第 ${lineNo} 行 keywords 为空，至少需要一个关键词`)
    }
    const normalizedKeywords: string[] = []
    for (const keyword of keywords) {
      const normalized = normalizeMatchText(keyword)
      if (normalized && !normalizedKeywords.includes(normalized)) {
        normalizedKeywords.push(normalized)
      }
    }
    if (normalizedKeywords.length === 0) {
      throw new Error(`知识库第 ${lineNo} 行 keywords 均为空白或不可匹配字符`)
    }
    let identity: FingerprintIdentity | undefined
    const meta = parsed.kb_meta as RawKbMeta | undefined
    if (meta !== undefined && meta !== null) {
      if (typeof meta !== 'object' || Array.isArray(meta)) {
        throw new Error(`知识库第 ${lineNo} 行 kb_meta 字段非法`)
      }
      const catalogId = typeof meta.catalog_id === 'string' ? meta.catalog_id.trim() : ''
      const releaseId = typeof meta.release_id === 'string' ? meta.release_id.trim() : ''
      const contentSha = typeof meta.content_sha256 === 'string' ? meta.content_sha256.trim() : ''
      const revision = typeof meta.revision === 'number' ? meta.revision : NaN
      if (
        !catalogId ||
        !releaseId ||
        !Number.isInteger(revision) ||
        revision < 1 ||
        contentSha.length !== 64 ||
        !/^[0-9a-fA-F]+$/.test(contentSha)
      ) {
        throw new Error(`知识库第 ${lineNo} 行 kb_meta 字段非法`)
      }
      identity = {
        catalog_id: catalogId,
        kb_id: id,
        revision,
        content_sha256: contentSha,
        release_id: releaseId,
      }
    }
    entries.push({
      id,
      title,
      summary,
      source,
      keywords,
      excerpt,
      normalized_keywords: normalizedKeywords,
      when: optionalString(parsed.when, 240),
      highlights: optionalStringArray(parsed.highlights, 6, 240),
      steps: optionalStringArray(parsed.steps, 8, 240),
      verify: optionalStringArray(parsed.verify, 4, 240),
      pitfalls: optionalStringArray(parsed.pitfalls, 6, 240),
      negative_result_checks: optionalStringArray(parsed.negative_result_checks, 6, 240),
      commands: optionalStringArray(parsed.commands, 4, 240),
      trap_tags: optionalStringArray(parsed.trap_tags, 10, 80),
      difficulty: optionalString(parsed.difficulty, 32),
      tech_kind: optionalString(parsed.tech_kind, 32),
      evidence_wp: optionalStringArray(parsed.evidence_wp, 12, 200),
      review_status: optionalString(parsed.review_status, 32),
      identity,
    })
  }
  return entries
}

/** Copy v2 card details onto a candidate, keeping the tool output bounded. */
export function attachCardDetails(candidate: FingerprintCandidate, entry: KbEntry): FingerprintCandidate {
  const list = (value: string[] | undefined): string[] => (Array.isArray(value) ? value : [])
  const trapTags = list(entry.trap_tags)
  const steps = list(entry.steps)
  const highlights = list(entry.highlights)
  const verify = list(entry.verify)
  const pitfalls = list(entry.pitfalls)
  const negativeChecks = list(entry.negative_result_checks)
  const commands = list(entry.commands)
  if (entry.when) candidate.when = entry.when
  if (entry.difficulty) candidate.difficulty = entry.difficulty
  if (entry.tech_kind) candidate.tech_kind = entry.tech_kind
  if (typeof entry.review_status === 'string' && entry.review_status) candidate.review_status = entry.review_status
  const evidence = list(entry.evidence_wp)
  if (evidence.length) candidate.evidence_wp = evidence.slice(0, 8)
  if (trapTags.length) candidate.trap_tags = trapTags.slice(0, 8)
  if (steps.length) candidate.steps = steps.slice(0, 6)
  if (highlights.length) candidate.highlights = highlights.slice(0, 4)
  if (verify.length) candidate.verify = verify.slice(0, 3)
  if (pitfalls.length) candidate.pitfalls = pitfalls.slice(0, 5)
  if (negativeChecks.length) candidate.negative_result_checks = negativeChecks.slice(0, 5)
  if (commands.length) candidate.commands = commands.slice(0, 3)
  return candidate
}

/** Load the configured KB (release/legacy/embedded) with revoked filtering and identity rules. */
export function loadKb(config: FingerprintConfig): KbEntry[] {
  const { text, meta } = readKbText(config)
  const entries = parseKbStr(text)
  if (meta.expected_entries !== undefined && entries.length !== meta.expected_entries) {
    throw new Error(`发布包条目数量不一致：清单 ${meta.expected_entries}，实际 ${entries.length}`)
  }
  let filtered = entries
  if (meta.revoked_ids.size > 0) {
    filtered = entries.filter(entry => {
      if (meta.revoked_ids.has(entry.id)) return false
      if (entry.identity) {
        const id = entry.identity
        if (
          meta.revoked_ids.has(`${id.kb_id}@${id.revision}`) ||
          meta.revoked_ids.has(`${id.kb_id}@r${id.revision}`)
        ) {
          return false
        }
      }
      return true
    })
  }
  for (const entry of filtered) {
    const valid =
      entry.identity &&
      meta.catalog_id &&
      meta.release_id &&
      entry.identity.catalog_id === meta.catalog_id &&
      entry.identity.release_id === meta.release_id &&
      entry.identity.kb_id === entry.id
    if (!valid) entry.identity = undefined
  }
  return filtered
}

export class KbCache {
  private path?: string
  private entries?: KbEntry[]

  load(config: FingerprintConfig): KbEntry[] {
    if (this.entries && this.path === config.kb_path) return this.entries
    const loaded = loadKb(config)
    this.path = config.kb_path
    this.entries = loaded
    return loaded
  }

  clear(): void {
    this.path = undefined
    this.entries = undefined
  }
}

/** Lowercase, map whitespace/control/underscore to single spaces, trim; keep hyphen/dot. */
export function normalizeMatchText(text: string): string {
  let out = ''
  let pendingSpace = false
  for (const ch of text) {
    if (/\s|\p{Cc}/u.test(ch) || ch === '_') {
      if (out.length > 0) pendingSpace = true
      continue
    }
    if (pendingSpace) {
      out += ' '
      pendingSpace = false
    }
    out += ch.toLowerCase()
  }
  return out
}

function isAsciiAlpha(ch: string | undefined): boolean {
  return ch !== undefined && /[A-Za-z]/.test(ch)
}

/** Keyword occurrence at ASCII-letter word boundaries; CJK matches as substring. */
export function containsKeyword(haystack: string, keyword: string): boolean {
  if (!haystack || !keyword) return false
  const first = Array.from(keyword)[0]
  const last = Array.from(keyword).at(-1)
  const needLeft = isAsciiAlpha(first)
  const needRight = isAsciiAlpha(last)
  let from = 0
  while (from <= haystack.length) {
    const index = haystack.indexOf(keyword, from)
    if (index < 0) return false
    const before = index > 0 ? haystack.slice(0, index).at(-1) : undefined
    const after = haystack.slice(index + keyword.length).charAt(0) || undefined
    if ((!needLeft || !isAsciiAlpha(before)) && (!needRight || !isAsciiAlpha(after))) {
      return true
    }
    from = index + 1
  }
}

export function describeKind(input: FingerprintInput): string {
  const probe = input.probe ?? {}
  const kind = (input.kind ?? 'text').toLowerCase()
  const parts: string[] = [kind]
  const mime = (probe.mime ?? '').trim()
  if (mime) parts.push(mime)
  if (kind === 'elf' && probe.elf) {
    for (const value of [
      probe.elf.class,
      probe.elf.endianness,
      probe.elf.elf_type,
      probe.elf.machine,
    ]) {
      if (value) parts.push(value)
    }
  } else if (kind === 'archive') {
    if (probe.archive) {
      if (probe.archive.format) parts.push(probe.archive.format)
      if (probe.archive.encrypted === true) parts.push('encrypted')
    } else if (probe.extension) {
      parts.push(probe.extension)
    }
  } else if (kind === 'image') {
    if (probe.image?.format) parts.push(probe.image.format)
  } else if (kind === 'pdf') {
    if (probe.pdf) {
      if (probe.pdf.header) parts.push(probe.pdf.header)
      if (probe.pdf.encrypted === true) parts.push('encrypted')
    }
  } else if (kind === 'binary' || kind === 'document') {
    if (probe.extension) parts.push(probe.extension)
  } else if (kind === 'other') {
    const extension = probe.extension
    if (extension === 'pcap' || extension === 'pcapng' || extension === 'cap') {
      parts.push('pcap traffic')
    } else if (extension === 'dmp' || extension === 'mem' || extension === 'vmem' || extension === 'raw') {
      parts.push('memory dump forensics')
    } else if (extension === 'img' || extension === 'iso' || extension === 'rom') {
      parts.push('磁盘镜像')
    } else if (extension === 'pyc') {
      parts.push('pyc python')
    } else if (extension === 'sqlite' || extension === 'sqlite3') {
      parts.push('sqlite')
    } else if (extension) {
      parts.push(extension)
    }
  }
  return parts.join(' ')
}

const WEIGHT_FILENAME = 1.0
const WEIGHT_KIND = 0.8
const WEIGHT_CONTENT = 0.6
const SCORE_DENOMINATOR = 2.0
const FLOAT_EPSILON = 1e-12

export function scoreCandidates(
  entries: KbEntry[],
  input: FingerprintInput,
  minScore: number,
  maxCandidates: number,
): FingerprintCandidate[] {
  if (maxCandidates === 0) return []
  const filenameSource = input.filename.trim() || input.probe?.filename || ''
  const filenameText = normalizeMatchText(filenameSource)
  const kindText = normalizeMatchText(describeKind(input))
  const contentSource = `${input.local_text ?? ''}\n${typeof input.text === 'string' ? input.text : ''}`.trim()
  const contentText = normalizeMatchText(contentSource)
  const candidates: FingerprintCandidate[] = []
  for (const entry of entries) {
    let filenameHit = false
    let kindHit = false
    let contentHit = false
    let rawScore = 0
    for (const keyword of entry.normalized_keywords) {
      const inFilename = containsKeyword(filenameText, keyword)
      const inKind = containsKeyword(kindText, keyword)
      const inContent = contentText.length > 0 && containsKeyword(contentText, keyword)
      if (!(inFilename || inKind || inContent)) continue
      if (inFilename) {
        filenameHit = true
        rawScore += WEIGHT_FILENAME
      } else if (inKind) {
        kindHit = true
        rawScore += WEIGHT_KIND
      } else {
        contentHit = true
        rawScore += WEIGHT_CONTENT
      }
      if (inKind) kindHit = true
      if (inContent) contentHit = true
    }
    if (rawScore <= 0) continue
    const score = Math.min(1, rawScore / SCORE_DENOMINATOR)
    if (score + FLOAT_EPSILON < minScore) continue
    const matchedFields: string[] = []
    if (filenameHit) matchedFields.push('filename')
    if (kindHit) matchedFields.push('kind')
    if (contentHit) matchedFields.push('content')
    const candidate: FingerprintCandidate = attachCardDetails({
      kb_id: entry.id,
      title: entry.title,
      score,
      source: entry.source,
      excerpt: entry.excerpt,
      matched_fields: matchedFields,
    }, entry)
    if (input.material_id !== undefined) candidate.material_version_id = input.material_id
    if (entry.identity) candidate.kb_ref = entry.identity
    candidates.push(candidate)
  }
  candidates.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  return candidates.slice(0, maxCandidates)
}

export function scoreTextCandidates(
  entries: KbEntry[],
  text: string,
  minScore: number,
  maxCandidates: number,
): FingerprintCandidate[] {
  if (maxCandidates === 0) return []
  const contentText = normalizeMatchText(text)
  if (!contentText) return []
  const candidates: FingerprintCandidate[] = []
  for (const entry of entries) {
    let hits = 0
    for (const keyword of entry.normalized_keywords) {
      if (containsKeyword(contentText, keyword)) hits += 1
    }
    if (hits === 0) continue
    const score = Math.min(1, (WEIGHT_CONTENT * hits) / SCORE_DENOMINATOR)
    if (score + FLOAT_EPSILON < minScore) continue
    const candidate: FingerprintCandidate = attachCardDetails({
      kb_id: entry.id,
      title: entry.title,
      score,
      source: entry.source,
      excerpt: entry.excerpt,
      matched_fields: ['content'],
    }, entry)
    if (entry.identity) candidate.kb_ref = entry.identity
    candidates.push(candidate)
  }
  candidates.sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score
    return a.kb_id < b.kb_id ? -1 : a.kb_id > b.kb_id ? 1 : 0
  })
  return candidates.slice(0, maxCandidates)
}

export function matchLocal(
  config: FingerprintConfig,
  entries: KbEntry[],
  input: FingerprintInput,
): FingerprintResult {
  const candidates = scoreCandidates(entries, input, config.min_score, config.max_candidates)
  return {
    status: (candidates.length ? 'ok' : 'no_match') as ModuleStatus,
    candidates,
    backend: 'local-keyword',
    duration_ms: 0,
    external_calls: 0,
  }
}

export function matchTextLocal(
  config: FingerprintConfig,
  entries: KbEntry[],
  text: string,
): FingerprintResult {
  const candidates = scoreTextCandidates(entries, text, config.min_score, config.max_candidates)
  return {
    status: (candidates.length ? 'ok' : 'no_match') as ModuleStatus,
    candidates,
    backend: 'local-keyword',
    duration_ms: 0,
    external_calls: 0,
  }
}
