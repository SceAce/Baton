/**
 * Deterministic query cleanup for public search.
 *
 * The DASCTF session showed that queries carrying the *current* event/season
 * name ("DASCTF 2026 冬季赛 …") mostly return event pages and irrelevant
 * articles, while a few distinctive phrases from the challenge statement hit
 * an old writeup immediately. This module only removes current-event/season
 * boilerplate and filler; it never removes versions, CVE IDs, class names,
 * filenames, quoted phrases or other distinctive evidence, and it falls back
 * to the original query whenever stripping would empty it.
 *
 * Input is expected to be already sanitized by privacy.prepareSearchQuery —
 * flag candidates and secrets are replaced before this runs so event-name
 * patterns never see `DASCTF{...}` tokens.
 */

export interface SearchQueryPlan {
  /** Original sanitized query. */
  original: string
  /** Query actually sent to the provider. */
  query: string
  changed: boolean
  notes: string[]
}

export interface SearchQueryOptions {
  /** Event/brand names treated as current-event noise (case-insensitive). */
  eventTerms?: string[]
  maxTokens?: number
  maxChars?: number
}

export const DEFAULT_SEARCH_EVENT_TERMS = ['DASCTF']
export const DEFAULT_SEARCH_MAX_TOKENS = 12
export const DEFAULT_SEARCH_MAX_CHARS = 220

const FILLER_RE = /(?:题目|题面|请问|帮我|一下)/g
const SEASON_RE = /(?:20\d{2}\s*)?(?:冬季赛|夏季赛|春季赛|秋季赛)/g
const TRACK_RES = [/AI\s*Agent\s*赛道/g, /AI\s*赛道/g, /圣诞夺旗夜/g]

const OPERATOR_RE = /^(?:-?)(?:site|lang|after|before|inurl|intitle|filetype|source):/i
const CVE_RE = /^(?:CVE|CWE|GHSA|CNVD|CNNVD)-\d{4}-\d{3,}$/i
const FILENAME_RE = /\.(?:zip|tar|gz|tgz|zst|7z|rar|php|html?|js|json|py|txt|pcap|pcapng|apk|exe|dll|so|jar|class|bin|elf|img|jpg|jpeg|png|gif|pdf|docx|xlsx|wasm)$/i

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

function normalizeQuery(raw: string): string {
  return (raw ?? '')
    .replace(/[\u201c\u201d]/g, '"')
    .replace(/\u3000/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
}

/** Drop a dangling quote so `"phrase` does not swallow the rest as protected. */
function balanceQuotes(text: string): string {
  let count = 0
  for (const ch of text) if (ch === '"') count += 1
  if (count % 2 === 0) return text
  const last = text.lastIndexOf('"')
  return `${text.slice(0, last)} ${text.slice(last + 1)}`.replace(/\s+/g, ' ').trim()
}

function eventNoiseRegex(eventTerms: string[]): RegExp {
  const brands = [...new Set((eventTerms ?? []).map(term => term.trim()).filter(Boolean))]
  const parts: string[] = []
  if (brands.length) {
    const alt = brands.map(escapeRegExp).join('|')
    parts.push(`(?:${alt})(?:\\s*20\\d{2})?(?:\\s*(?:冬季赛|夏季赛|春季赛|秋季赛))?`)
  }
  parts.push(SEASON_RE.source)
  for (const re of TRACK_RES) parts.push(re.source)
  return new RegExp(parts.join('|'), 'gi')
}

/** Tokens that carry distinctive evidence and are kept in original order. */
export function isProtectedSearchToken(token: string): boolean {
  if (!token) return false
  if (OPERATOR_RE.test(token)) return true
  if (token === 'OR' || token === 'AND' || token === 'NOT') return true
  if (CVE_RE.test(token)) return true
  if (/^[A-Za-z0-9_.-]*\d+\.\d+/.test(token)) return true
  if (FILENAME_RE.test(token)) return true
  if (/[_/\\]|::|->|@/.test(token)) return true
  if (/[a-z][A-Z]/.test(token)) return true
  if (/^[A-Za-z]{2,}\d+[A-Za-z0-9]*$/.test(token)) return true
  if (/[\u4e00-\u9fff]/.test(token) && /\d/.test(token)) return true
  return false
}

interface Segment {
  text: string
  quoted: boolean
}

function splitQuoted(text: string): Segment[] {
  const segments: Segment[] = []
  let buffer = ''
  let index = 0
  while (index < text.length) {
    if (text[index] === '"') {
      const end = text.indexOf('"', index + 1)
      if (end !== -1) {
        // Keep a negation prefix attached: `-"广告"` is one search operator,
        // not `-` followed by a separate phrase.
        let prefix = ''
        if (buffer.endsWith('-') && (buffer.length === 1 || /\s$/.test(buffer.slice(0, -1)))) {
          prefix = '-'
          buffer = buffer.slice(0, -1)
        }
        if (buffer.trim()) segments.push({ text: buffer, quoted: false })
        buffer = ''
        segments.push({ text: prefix + text.slice(index, end + 1), quoted: true })
        index = end + 1
        continue
      }
    }
    buffer += text[index]
    index += 1
  }
  if (buffer.trim()) segments.push({ text: buffer, quoted: false })
  return segments
}

/**
 * Rewrite one sanitized query. Pure and idempotent: applying it to its own
 * output returns the same query and `changed: false`.
 */
export function rewriteSearchQuery(raw: string, options: SearchQueryOptions = {}): SearchQueryPlan {
  const normalized = normalizeQuery(raw)
  const original = normalized
  if (!normalized) return { original, query: '', changed: false, notes: [] }

  const maxTokens = Math.max(1, options.maxTokens ?? DEFAULT_SEARCH_MAX_TOKENS)
  const maxChars = Math.max(1, options.maxChars ?? DEFAULT_SEARCH_MAX_CHARS)
  const eventRe = eventNoiseRegex(options.eventTerms ?? DEFAULT_SEARCH_EVENT_TERMS)
  const notes: string[] = []
  const kept: Array<{ text: string; protected: boolean }> = []
  let charCount = 0
  let removed = false
  let compressed = false

  for (const segment of splitQuoted(balanceQuotes(normalized))) {
    if (segment.quoted) {
      kept.push({ text: segment.text, protected: true })
      charCount += segment.text.length
      continue
    }
    let text = segment.text
    const beforeNoise = text
    text = text.replace(eventRe, ' ')
    // Filler words are only stripped from ordinary (non-quoted) text.
    text = text.replace(FILLER_RE, ' ')
    if (text !== beforeNoise) removed = true
    for (const rawToken of text.split(/\s+/).filter(Boolean)) {
      const token = rawToken.replace(/^[:：,，。;；]+|[:：,，。;；]+$/g, '')
      if (!token) continue
      const isProtected = isProtectedSearchToken(token)
      if (isProtected) {
        kept.push({ text: token, protected: true })
        charCount += token.length + 1
        continue
      }
      if (kept.length >= maxTokens || charCount + token.length > maxChars) {
        compressed = true
        continue
      }
      kept.push({ text: token, protected: false })
      charCount += token.length + 1
    }
  }

  const output = kept.map(item => item.text).join(' ').trim()
  const hasCore = kept.some(item => /[\p{L}\p{N}]/u.test(item.text))
  if (!output || !hasCore) {
    return { original, query: original, changed: false, notes: ['kept_original_empty'] }
  }
  if (removed) notes.push('removed_noise')
  if (compressed) notes.push('compressed_to_budget')
  const changed = output !== original
  if (!changed) return { original, query: original, changed: false, notes: [] }
  return { original, query: output, changed: true, notes }
}
