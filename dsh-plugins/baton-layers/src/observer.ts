import { chmodSync, existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, statSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { nowRfc3339, sha256Hex, truncateHard } from './util.ts'

/** Maximum number of characters kept in a stored excerpt. */
export const MAX_EXCERPT_CHARS = 300
/** Maximum number of log lines scanned for one report. */
export const MAX_LOG_LINES = 20_000
/** Maximum number of bytes read from one attempt/log file. */
export const MAX_LOG_BYTES = 4 * 1024 * 1024

/** Flag-like token: 2..=32 ASCII identifier chars, then a braced body.
 *  A digit may lead the prefix so `0CTF{...}` is captured whole instead of
 *  being truncated to `CTF{...}`; `scanText` still requires a letter inside. */
const CANDIDATE_RE = /[A-Za-z0-9][A-Za-z0-9_]{1,31}\{[^{}\r\n]{1,240}\}/g

export interface TextCandidate {
  value: string
  excerpt: string
  line: number
}

/** Detection from a candidate finding in a report/result. */
export function findingExcerpt(finding: { excerpt?: string; location?: string }, value: string): string {
  const provided = finding.excerpt?.trim()
  const location = finding.location?.trim()
  let raw: string
  if (provided && location && !provided.includes(location)) raw = `${provided} @ ${location}`
  else if (provided) raw = provided
  else if (location) raw = `${value} @ ${location}`
  else raw = value
  return sanitizeExcerpt(raw)
}

function flattenChar(ch: string): string {
  if (
    ch === '\r' ||
    ch === '\n' ||
    ch === '\t' ||
    ch === '\u0085' ||
    ch === '\u2028' ||
    ch === '\u2029' ||
    /\p{Cc}/u.test(ch)
  ) {
    return ' '
  }
  return ch
}

/** Flatten control characters/whitespace and truncate, keeping match offsets aligned. */
export function sanitizeExcerpt(raw: string): string {
  const flattened = Array.from(raw, flattenChar).join('')
  const collapsed = flattened.trim().split(/\s+/u).filter(Boolean).join(' ')
  return truncateHard(collapsed, MAX_EXCERPT_CHARS)
}

function excerptForMatch(line: string, matchStart: number, matchEnd: number): string {
  const flat = Array.from(line, flattenChar)
  const total = flat.length
  if (total <= MAX_EXCERPT_CHARS) return flat.join('').trim()
  const matchStartChars = Math.min(Array.from(line.slice(0, matchStart)).length, total)
  const matchEndChars = Math.min(Array.from(line.slice(0, matchEnd)).length, total)
  const matchLen = Math.max(0, matchEndChars - matchStartChars)
  if (matchLen >= MAX_EXCERPT_CHARS) {
    return flat.slice(matchStartChars, matchStartChars + MAX_EXCERPT_CHARS).join('')
  }
  const reserveLead = matchStartChars > 0 ? 1 : 0
  const reserveTrail = matchEndChars < total ? 1 : 0
  const contentLen = Math.max(matchLen, MAX_EXCERPT_CHARS - reserveLead - reserveTrail)
  let begin = Math.max(0, matchStartChars - Math.floor((contentLen - matchLen) / 2))
  if (begin + contentLen > total) begin = total - contentLen
  const finish = begin + contentLen
  let out = ''
  if (begin > 0) out += '…'
  out += flat.slice(begin, finish).join('')
  if (finish < total) out += '…'
  return truncateHard(out.trim(), MAX_EXCERPT_CHARS)
}

/** C/C++ brace-init of a `*_t` identifier with a numeric literal (not a flag). */
function isCodeTypeNumericConstructor(value: string): boolean {
  const open = value.indexOf('{')
  if (open <= 0 || !value.endsWith('}')) return false
  const prefix = value.slice(0, open)
  const inner = value.slice(open + 1, -1)
  if (!prefix.endsWith('_t') || !/^[A-Za-z][A-Za-z0-9_]*$/.test(prefix)) return false
  const body = inner.replace(/^[+-]/, '')
  if (/^0[xX]/.test(body)) return /^0[xX][0-9a-fA-F]+$/.test(body)
  return /^[0-9]+$/.test(body)
}

const CODE_KEYWORDS = new Set([
  'try', 'catch', 'if', 'else', 'for', 'while', 'switch', 'function', 'var', 'let', 'const',
  'return', 'class', 'new', 'typeof', 'throw', 'do', 'with', 'case', 'default', 'import',
  'export', 'async', 'await', 'yield', 'struct', 'enum', 'union', 'namespace', 'using', 'std',
  'auto', 'void', 'int', 'char', 'bool', 'float', 'double', 'long', 'short', 'unsigned',
  'signed', 'static', 'constexpr', 'template', 'typename', 'operator', 'sizeof', 'alignof',
  'decltype', 'noexcept', 'override', 'final', 'public', 'private', 'protected', 'virtual',
  'inline', 'extern', 'volatile', 'mutable', 'friend', 'explicit', 'register', 'thread_local',
  'goto', 'break', 'continue', 'finally', 'interface', 'impl', 'match',
])

const HTML_TAGS = new Set([
  'a', 'body', 'button', 'code', 'div', 'footer', 'form', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6',
  'header', 'html', 'img', 'input', 'label', 'li', 'main', 'nav', 'ol', 'p', 'pre', 'section',
  'select', 'span', 'style', 'script', 'table', 'td', 'textarea', 'th', 'tr', 'ul',
])

/** JSON escapes that can glue a letter onto a flag when scanning raw JSON text. */
const JSON_ESCAPE_LETTERS = new Set(['n', 'r', 't', 'b', 'f'])

/** Known lowercase flag prefixes; used only to suppress template/code noise from
 *  agent *input* text (e.g. `inv{i}`, `sample_flag{abc_123}`). Unknown uppercase
 *  prefixes and any tool-output candidates remain eligible. */
const KNOWN_FLAG_PREFIXES = new Set([
  'flag', 'ctf', 'ctf2', 'd3ctf', 'dasctf', 'nssctf', 'gxyctf', '0ctf', 'ctfshow', 'ctfhub',
  'ccb', 'ciscn', 'cisnc', 'qwb', 'rwctf', 'hxp', 'lactf', 'uiuctf', 'corctf', 'idek', 'irisctf',
  'amateursctf', 'kalmar', 'sekaictf', 'snakeCTF', 'newstarctf', 'nctf', 'moectf', 'sctf', 'actf',
  'buuctf', 'geekgame', 'l3ctf', 'ctflearn', 'picoctf', 'htb', 'thm',
].map(prefix => prefix.toLowerCase()))

export interface DetectOptions {
  /** `input` applies stricter template filters; `tool`/`log` keep the permissive defaults. */
  source?: 'tool' | 'input' | 'log'
}

/** Source-code constructs that merely look like `identifier{...}`. */
function isCodeConstruct(value: string, line = '', matchStart = -1, options: DetectOptions = {}): boolean {
  const open = value.indexOf('{')
  if (open <= 0 || !value.endsWith('}')) return false
  const rawPrefix = value.slice(0, open)
  if (!/[A-Za-z]/.test(rawPrefix)) return true
  const prefix = value.slice(0, open).toLowerCase()
  if (CODE_KEYWORDS.has(prefix)) return true
  const inner = value.slice(open + 1, -1)
  // Empty / whitespace-only / ellipsis bodies are placeholders or CSS blocks,
  // never a flag. `AbstractAdapter{ }` (Flysystem snippet) is caught here.
  if (!inner.trim()) return true
  if (/^[.\s…]+$/.test(inner)) return true
  // Template/format strings and code-shaped bodies: `entry_{i:04d}`,
  // `splice_from_pipe_{begin,end,next}`, `inv{i+1}`. These are not flag values;
  // real flags may contain one `:` (`DASCTF{key:value}`) but not a printf format
  // specifier, a bare comma identifier list or an arithmetic expression.
  if (/:[0-9]*[dox]\b/i.test(inner)) return true
  if (/^[a-z_][a-z0-9_]*(?:\s*,\s*[a-z_][a-z0-9_]*)+$/i.test(inner)) return true
  if (/^[A-Za-z_][A-Za-z0-9_]*(?:\s*[+\-*/]\s*[A-Za-z0-9_]+)+$/.test(inner)) return true
  // Input commands/scripts routinely contain template placeholders such as
  // `inv{i}`, `tarprobe{i}`, `sample_flag{abc_123}` or `decode_{name}`. Only
  // apply this stricter single-identifier rule to input text: a tool result may
  // legitimately contain an unknown short lowercase flag.
  if (
    options.source === 'input' &&
    rawPrefix === rawPrefix.toLowerCase() &&
    !KNOWN_FLAG_PREFIXES.has(prefix) &&
    /^[a-z_][a-z0-9_]*$/.test(inner)
  ) {
    return true
  }
  // C++/Rust single-quoted brace-init (`Foo{'a'}`) stays code; a quoted flag
  // value (the EasyVEH apostrophe case) is kept because `'` is allowed inside.
  if (/^(?:'(?:[^'\\]|\\.)*'\s*,?\s*)+$/.test(inner)) return true
  // LaTeX command argument: `\section{intro}`, `\mathbf{x}`, `\limits_{n}`.
  if (matchStart > 0 && line[matchStart - 1] === '\\') return true
  // Regex/template bodies: `DASCTF{[A-Za-z0-9_]+}`, `flag{[^}]*}`, `flag{%s}`.
  if (/(?:\\[dwsbDWSB]|\[\^?[^\]]*\]|\(\?:|\.\*|\.\+|\.\?|%[sdvifx])/.test(inner)) return true
  // CSS declarations (`div{color:red}`, `.btn{...}`, `a:hover{...}`). Only when
  // the body is a plain property list and the context is clearly CSS.
  if (
    /^\s*[a-z-]+\s*:\s*[^;{}]+(?:\s*;\s*[a-z-]+\s*:\s*[^;{}]+)*\s*$/.test(inner) &&
    (HTML_TAGS.has(prefix) ||
      /^(?:hover|focus|active|before|after|first-child|last-child)$/.test(prefix) ||
      (matchStart > 0 && '.#'.includes(line[matchStart - 1] as string)))
  ) {
    return true
  }
  // Remaining code-ish characters stay filtered, but stop at the apostrophe
  // so ordinary flags containing `'` are not lost.
  return /["();\\]/.test(inner)
}

function scanText(text: string, maxLines?: number, options: DetectOptions = {}): TextCandidate[] {
  const out: TextCandidate[] = []
  const lines = text.split(/\r?\n/)
  for (let index = 0; index < lines.length; index += 1) {
    if (maxLines !== undefined && index >= maxLines) break
    const line = lines[index] as string
    const re = new RegExp(CANDIDATE_RE.source, 'g')
    let match: RegExpExecArray | null
    while ((match = re.exec(line)) !== null) {
      let value = match[0].trim()
      let start = match.index
      // Raw JSON text (`"hello\nflag{...}"`) makes the regex start at the
      // escape letter, yielding `nflag{...}`. Strip it when the match is
      // immediately preceded by a backslash and another letter remains.
      if (start > 0 && line[start - 1] === '\\' && JSON_ESCAPE_LETTERS.has(value[0] as string)) {
        const stripped = value.slice(1)
        if (stripped.length >= 3 && /^[A-Za-z0-9][A-Za-z0-9_]{1,31}\{/.test(stripped)) {
          value = stripped
          start += 1
        }
      }
      if (!value) continue
      if (isCodeTypeNumericConstructor(value) || isCodeConstruct(value, line, start, options)) continue
      out.push({ value, excerpt: excerptForMatch(line, start, match.index + match[0].length), line: index + 1 })
    }
  }
  return out
}

/** Find flag-like candidates in free text (report fields, tool output).
 *  Pass `{source:'input'}` when scanning tool arguments so template/code noise
 *  is filtered more aggressively; `tool`/`log` stay permissive. */
export function detectCandidatesInText(text: string, options: DetectOptions = {}): TextCandidate[] {
  return scanText(text, undefined, options)
}

/** Scan attempt/log content with the line cap. */
export function scanLogCandidates(text: string): TextCandidate[] {
  return scanText(text, MAX_LOG_LINES, { source: 'log' })
}

export function detectCandidateValues(text: string): string[] {
  return detectCandidatesInText(text).map(candidate => candidate.value)
}

/** Normalize a candidate value for grouping (trim quotes/punctuation, collapse spaces). */
export function normalizeCandidateValue(value: string): string {
  let out = value.trim()
  // Trim one matching outer pair of edge quotes/punctuation repeatedly, the
  // way Rust's trim_matches(['`','"','\'', ...]) removes all instances.
  while (out.length > 0) {
    const first = out[0] as string
    const last = out[out.length - 1] as string
    if (isLeadingTrim(first)) {
      out = out.slice(1).trim()
      continue
    }
    if (isTrailingTrim(last)) {
      out = out.slice(0, -1).trim()
      continue
    }
    break
  }
  return out.split(/\s+/).filter(Boolean).join(' ')
}

function isLeadingTrim(ch: string): boolean {
  return "`\"'“”‘’".includes(ch)
}

function isTrailingTrim(ch: string): boolean {
  return "`\"'“”‘’. ,;:!?。，；：！？".includes(ch)
}

export type CandidateStatus = 'pending' | 'confirmed' | 'excluded'

export interface CandidateSource {
  kind: string
  tool_name?: string
  call_id?: string
  session_id?: string
  excerpt?: string
  line?: number
  at: string
}

export interface CandidateRecord {
  id: string
  value: string
  status: CandidateStatus
  sources: CandidateSource[]
  /** Sessions that reported this value (populated on the aggregate view). */
  session_ids?: string[]
  first_seen_at: string
  updated_at: string
  decided_at?: string
  decision_note?: string
}

export interface CandidateEventInput {
  event_id: string
  value: string
  kind?: string
  tool_name?: string
  call_id?: string
  session_id?: string
  excerpt?: string
  line?: number
  material_versions?: string[]
}

export interface CandidateIngestResult {
  event_id: string
  candidate_id: string
  created: boolean
  merged_source: boolean
  skipped_replay: boolean
}

interface StoredCandidates {
  version: 1
  event_ids: Record<string, string>
  candidates: CandidateRecord[]
}

function candidateGroupKey(value: string, materialVersions: string[]): string {
  return sha256Hex(`${normalizeCandidateValue(value)}\n${materialVersions.join(',')}`)
}

export interface CandidateStoreCounts {
  total: number
  pending: number
  confirmed: number
  excluded: number
}

/** Durable, idempotent candidate registry for the Observer layer. */
export class CandidateStore {
  private readonly file: string
  private data: StoredCandidates

  constructor(file: string) {
    this.file = file
    this.data = this.load()
  }

  get path(): string {
    return this.file
  }

  private load(): StoredCandidates {
    if (!existsSync(this.file)) return { version: 1, event_ids: {}, candidates: [] }
    try {
      const parsed = JSON.parse(readFileSync(this.file, 'utf8')) as Partial<StoredCandidates>
      if (!parsed || typeof parsed !== 'object') throw new Error('not an object')
      return {
        version: 1,
        event_ids: parsed.event_ids && typeof parsed.event_ids === 'object' ? parsed.event_ids : {},
        candidates: Array.isArray(parsed.candidates) ? (parsed.candidates as CandidateRecord[]) : [],
      }
    } catch {
      // A corrupted candidate file must not break the plugin; start clean and
      // keep the broken file aside for inspection.
      try {
        renameSync(this.file, `${this.file}.corrupt-${Date.now()}`)
      } catch {
        // ignore
      }
      return { version: 1, event_ids: {}, candidates: [] }
    }
  }

  private persist(): void {
    const dir = dirname(this.file)
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    const tmp = join(dir, `.${Date.now()}-${Math.random().toString(16).slice(2)}.tmp`)
    writeFileSync(tmp, JSON.stringify(this.data, null, 2), { encoding: 'utf8', mode: 0o600 })
    try {
      renameSync(tmp, this.file)
      chmodSync(this.file, 0o600)
    } catch (error) {
      try { unlinkSync(tmp) } catch { /* ignore */ }
      throw error
    }
  }

  /** Re-read the candidate file after an external write (idempotent). */
  refresh(): void {
    this.data = this.load()
  }

  /** Drop non-pending history while keeping replay ids and human decisions. */
  clear(status?: CandidateStatus): number {
    const before = this.data.candidates.length
    if (!status) {
      this.data = { version: 1, event_ids: {}, candidates: [] }
    } else {
      this.data.candidates = this.data.candidates.filter(candidate => candidate.status !== status)
    }
    const removed = before - this.data.candidates.length
    if (removed > 0) this.persist()
    return removed
  }

  list(): CandidateRecord[] {
    return this.data.candidates.map(candidate => ({
      ...candidate,
      sources: candidate.sources.map(source => ({ ...source })),
    }))
  }

  counts(): { total: number; pending: number; confirmed: number; excluded: number } {
    const counts = { total: this.data.candidates.length, pending: 0, confirmed: 0, excluded: 0 }
    for (const candidate of this.data.candidates) counts[candidate.status] += 1
    return counts
  }

  ingest(events: CandidateEventInput[]): CandidateIngestResult[] {
    const results: CandidateIngestResult[] = []
    const now = nowRfc3339()
    let changed = false
    for (const event of events) {
      const value = normalizeCandidateValue(event.value)
      if (!value) continue
      const replay = this.data.event_ids[event.event_id]
      if (replay !== undefined) {
        results.push({ event_id: event.event_id, candidate_id: replay, created: false, merged_source: false, skipped_replay: true })
        continue
      }
      const key = candidateGroupKey(value, event.material_versions ?? [])
      let candidate = this.data.candidates.find(item => item.id === key)
      let created = false
      let mergedSource = false
      if (!candidate) {
        candidate = {
          id: key,
          value,
          status: 'pending',
          sources: [],
          first_seen_at: now,
          updated_at: now,
        }
        this.data.candidates.push(candidate)
        created = true
      }
      const source: CandidateSource = {
        kind: event.kind ?? 'tool',
        at: now,
      }
      if (event.tool_name) source.tool_name = event.tool_name
      if (event.call_id) source.call_id = event.call_id
      if (event.session_id) source.session_id = event.session_id
      if (event.excerpt) source.excerpt = sanitizeExcerpt(event.excerpt)
      if (event.line !== undefined) source.line = event.line
      const duplicate = candidate.sources.some(existing =>
        existing.kind === source.kind &&
        existing.tool_name === source.tool_name &&
        existing.call_id === source.call_id &&
        existing.line === source.line &&
        existing.excerpt === source.excerpt,
      )
      if (!duplicate) {
        candidate.sources.push(source)
        mergedSource = !created
        candidate.updated_at = now
      }
      this.data.event_ids[event.event_id] = candidate.id
      results.push({ event_id: event.event_id, candidate_id: candidate.id, created, merged_source: mergedSource, skipped_replay: false })
      changed = true
    }
    if (changed) this.persist()
    return results
  }

  decide(candidateId: string, status: CandidateStatus, note?: string): CandidateRecord | undefined {
    const candidate = this.data.candidates.find(item => item.id === candidateId)
    if (!candidate) return undefined
    if (candidate.status === status && (note === undefined || note === candidate.decision_note)) {
      return candidate
    }
    candidate.status = status
    candidate.decided_at = status === 'pending' ? undefined : nowRfc3339()
    candidate.updated_at = nowRfc3339()
    if (status === 'pending') delete candidate.decision_note
    else if (note !== undefined) candidate.decision_note = note.slice(0, 2000)
    this.persist()
    return candidate
  }

  /** Ingest detections from one tool result, deduped by call identity. */
  ingestToolResult(input: {
    toolName: string
    callId?: string
    sessionId?: string
    text: string
    /** Where the text came from: `tool` result (default) or `input` arguments. */
    kind?: string
  }): CandidateIngestResult[] {
    const kind = input.kind ?? 'tool'
    const detections = detectCandidatesInText(input.text, { source: kind === 'input' ? 'input' : 'tool' })
    if (detections.length === 0) return []
    return this.ingest(
      detections.map((found, index) => ({
        event_id: `tool:${input.callId ?? input.toolName}:${index}:${sha256Hex(found.value).slice(0, 12)}`,
        value: found.value,
        kind,
        tool_name: input.toolName,
        call_id: input.callId,
        session_id: input.sessionId,
        excerpt: found.excerpt,
        line: found.line,
      })),
    )
  }

  /** Scan a bounded attempt/log file from data_dir (refuses traversal/symlinks/oversized files). */
  ingestLogFile(input: {
    dataDir: string
    relPath: string
    toolName?: string
    callId?: string
    sessionId?: string
  }): CandidateIngestResult[] {
    const text = readBoundedLog(input.dataDir, input.relPath)
    if (!text) return []
    const detections = scanLogCandidates(text)
    if (detections.length === 0) return []
    return this.ingest(
      detections.map((found, index) => ({
        event_id: `log:${input.callId ?? input.relPath}:${index}:${sha256Hex(found.value).slice(0, 12)}`,
        value: found.value,
        kind: 'log',
        tool_name: input.toolName,
        call_id: input.callId,
        session_id: input.sessionId,
        excerpt: found.excerpt,
        line: found.line,
      })),
    )
  }
}

/** Normalize an untrusted session key into a safe, stable bucket name. */
export function bucketNameForSession(sessionId: string | undefined): string {
  const raw = (sessionId ?? '').trim()
  if (!raw) return GLOBAL_BUCKET
  // Only `[A-Za-z0-9_-]` may appear in the directory name; anything else is
  // hashed so a session id can never escape the observer directory.
  if (/^[A-Za-z0-9_-]{1,120}$/.test(raw)) return raw
  return `h_${sha256Hex(raw).slice(0, 32)}`
}

export const GLOBAL_BUCKET = '_global'

/**
 * Per-session Observer buckets.
 *
 * Every session gets its own candidate file under `observer/sessions/<bucket>/candidates.json`;
 * events without a session id land in the `_global` bucket. A read without a bucket
 * aggregates across all buckets so the panel can show a fleet view, while
 * per-session views never mix candidates from another session.
 */
export class ObserverHub {
  private readonly root: string
  private stores = new Map<string, CandidateStore>()

  constructor(rootDir: string) {
    this.root = rootDir
    this.migrateLegacyFile()
  }

  /**
   * Move a pre-bucketing `observer/candidates.json` (with candidates) into the
   * `_global` bucket once. An empty legacy file is left alone (it carries no
   * data to preserve).
   */
  private migrateLegacyFile(): void {
    const legacy = join(this.root, 'candidates.json')
    try {
      if (!existsSync(legacy)) return
      const parsed = JSON.parse(readFileSync(legacy, 'utf8')) as Partial<StoredCandidates>
      const hasData = Array.isArray(parsed.candidates) && parsed.candidates.length > 0
      if (!hasData) return
      const target = this.fileFor(GLOBAL_BUCKET)
      if (existsSync(target)) return // already migrated (or a fresh bucket exists)
      mkdirSync(dirname(target), { recursive: true, mode: 0o700 })
      renameSync(legacy, target)
      chmodSync(target, 0o600)
    } catch {
      // A broken legacy file must not break the plugin; leave it for inspection.
    }
  }

  private fileFor(bucket: string): string {
    return join(this.root, 'sessions', bucket, 'candidates.json')
  }

  /** Store for one bucket, created on demand. */
  store(sessionId: string | undefined): CandidateStore {
    const bucket = bucketNameForSession(sessionId)
    let store = this.stores.get(bucket)
    if (!store) {
      store = new CandidateStore(this.fileFor(bucket))
      this.stores.set(bucket, store)
    }
    return store
  }

  /** Session ids that have a bucket on disk, sorted by most recent activity first. */
  buckets(): string[] {
    let entries: string[]
    try {
      entries = readdirSync(join(this.root, 'sessions'))
    } catch {
      return []
    }
    const out: Array<{ bucket: string; mtime: number }> = []
    for (const bucket of entries) {
      try {
        const path = this.fileFor(bucket)
        if (!existsSync(path)) continue
        out.push({ bucket, mtime: statSync(path).mtimeMs })
      } catch { /* ignore unreadable buckets */ }
    }
    return out.sort((a, b) => b.mtime - a.mtime).map(item => item.bucket)
  }

  /** Refresh each loaded store from disk and pick up buckets created elsewhere. */
  refresh(): void {
    for (const store of this.stores.values()) store.refresh()
  }

  /** Aggregate view across every bucket (or one bucket when `sessionId` is given). */
  view(sessionId?: string): {
    session_id?: string
    counts: CandidateStoreCounts
    candidates: CandidateRecord[]
    buckets: Array<{ session_id: string; counts: CandidateStoreCounts }>
  } {
    // Bucket summaries are always attached so the panel can offer a switcher
    // from any view.
    const buckets: Array<{ session_id: string; counts: CandidateStoreCounts }> = []
    const all: CandidateRecord[] = []
    for (const bucket of this.buckets()) {
      // Note: the global bucket is keyed by the sentinel name on disk.
      const store = this.store(bucket === GLOBAL_BUCKET ? undefined : bucket)
      const counts = store.counts()
      buckets.push({ session_id: bucket, counts })
      all.push(...store.list())
    }
    if (sessionId !== undefined) {
      const store = this.store(sessionId)
      return { session_id: bucketNameForSession(sessionId), counts: store.counts(), candidates: store.list(), buckets }
    }
    // The same value reported by two sessions shares one candidate id (the id
    // is derived from the normalized value). /state and the panel aggregate
    // view therefore merge same-id records instead of showing duplicates or
    // counting them twice; per-session views stay isolated.
    const merged = mergeCandidateRecords(all)
    const counts: CandidateStoreCounts = { total: merged.length, pending: 0, confirmed: 0, excluded: 0 }
    for (const candidate of merged) counts[candidate.status] += 1
    return { counts, candidates: merged, buckets }
  }

  /**
   * Lightweight per-session summary for ambient UI (the Session row badge and
   * its hover card). Unlike {@link view}, this never merges candidates from
   * different buckets: each entry stays scoped to exactly one Session, and
   * only the most recent pending values are included so the payload stays
   * small when hundreds of dead buckets exist on disk.
   */
  summary(limit = 3): {
    counts: CandidateStoreCounts
    sessions: Array<{
      session_id: string
      counts: CandidateStoreCounts
      latest_at?: string
      pending_candidates: Array<{
        id: string
        value: string
        first_seen_at: string
        updated_at: string
        source_count: number
      }>
    }>
  } {
    const sessions: Array<{
      session_id: string
      counts: CandidateStoreCounts
      latest_at?: string
      pending_candidates: Array<{
        id: string
        value: string
        first_seen_at: string
        updated_at: string
        source_count: number
      }>
    }> = []
    const total: CandidateStoreCounts = { total: 0, pending: 0, confirmed: 0, excluded: 0 }
    for (const bucket of this.buckets()) {
      const store = this.store(bucket === GLOBAL_BUCKET ? undefined : bucket)
      const counts = store.counts()
      total.total += counts.total
      total.pending += counts.pending
      total.confirmed += counts.confirmed
      total.excluded += counts.excluded
      const records = store.list()
      let latest: string | undefined
      for (const record of records) {
        const stamp = record.updated_at || record.first_seen_at
        if (stamp && (!latest || stamp > latest)) latest = stamp
      }
      const pending = records
        .filter(record => record.status === 'pending')
        .sort((a, b) => (b.updated_at || b.first_seen_at || '').localeCompare(a.updated_at || a.first_seen_at || ''))
        .slice(0, Math.max(0, limit))
        .map(record => ({
          id: record.id,
          value: record.value,
          first_seen_at: record.first_seen_at,
          updated_at: record.updated_at,
          source_count: record.sources.length,
        }))
      sessions.push({
        session_id: bucket,
        counts,
        ...(latest === undefined ? {} : { latest_at: latest }),
        pending_candidates: pending,
      })
    }
    return { counts: total, sessions }
  }

  /** Clear candidates in every bucket (used by the aggregate "全部会话" view). */
  clearAll(status?: CandidateStatus): number {
    let removed = 0
    for (const bucket of this.buckets()) {
      const store = this.store(bucket === GLOBAL_BUCKET ? undefined : bucket)
      removed += store.clear(status)
    }
    return removed
  }

  /** Find a candidate across buckets (needed by decision routes that only carry the id). */
  locate(candidateId: string): CandidateStore | undefined {
    for (const bucket of this.buckets()) {
      const store = this.store(bucket === GLOBAL_BUCKET ? undefined : bucket)
      if (store.list().some(candidate => candidate.id === candidateId)) return store
    }
    return undefined
  }

  /**
   * Apply a human decision. With an explicit session id only that bucket is
   * touched; from the aggregate view an id may exist in several buckets, so
   * the decision is applied to every bucket that contains it (otherwise the
   * same value would stay pending in another session and re-appear as such).
   */
  decide(
    candidateId: string,
    status: CandidateStatus,
    note?: string,
    sessionId?: string,
  ): CandidateRecord | undefined {
    if (sessionId !== undefined && sessionId !== '') {
      return this.store(sessionId).decide(candidateId, status, note)
    }
    let first: CandidateRecord | undefined
    for (const bucket of this.buckets()) {
      const store = this.store(bucket === GLOBAL_BUCKET ? undefined : bucket)
      if (!store.list().some(candidate => candidate.id === candidateId)) continue
      const updated = store.decide(candidateId, status, note)
      if (updated && !first) first = updated
    }
    return first
  }
}

function sourceIdentity(source: CandidateSource): string {
  return [
    source.kind,
    source.tool_name ?? '',
    source.call_id ?? '',
    source.line ?? '',
    source.session_id ?? '',
    source.excerpt ?? '',
  ].join('\u0000')
}

/** Merge per-bucket records that share a normalized value/id for aggregate reads. */
function mergeCandidateRecords(records: CandidateRecord[]): CandidateRecord[] {
  const byId = new Map<string, CandidateRecord>()
  for (const record of records) {
    const existing = byId.get(record.id)
    if (!existing) {
      const merged: CandidateRecord = {
        ...record,
        sources: record.sources.map(source => ({ ...source })),
        session_ids: [...new Set(record.sources.map(source => source.session_id).filter(Boolean) as string[])],
      }
      byId.set(record.id, merged)
      continue
    }
    for (const source of record.sources) {
      const key = sourceIdentity(source)
      if (!existing.sources.some(item => sourceIdentity(item) === key)) {
        existing.sources.push({ ...source })
      }
    }
    existing.session_ids = [
      ...new Set([
        ...(existing.session_ids ?? []),
        ...record.sources.map(source => source.session_id).filter(Boolean) as string[],
      ]),
    ]
    if (record.first_seen_at < existing.first_seen_at) existing.first_seen_at = record.first_seen_at
    if (record.updated_at > existing.updated_at) existing.updated_at = record.updated_at
    // Human decision precedence: confirmed > pending > excluded.
    if (record.status === 'confirmed' && existing.status !== 'confirmed') {
      existing.status = 'confirmed'
      existing.decided_at = record.decided_at ?? existing.decided_at
      existing.decision_note = record.decision_note ?? existing.decision_note
    } else if (existing.status === 'excluded' && record.status === 'pending') {
      existing.status = 'pending'
      delete existing.decided_at
      delete existing.decision_note
    } else if (existing.status === 'excluded' && record.status === 'excluded') {
      if (record.updated_at >= existing.updated_at) {
        existing.decided_at = record.decided_at ?? existing.decided_at
        existing.decision_note = record.decision_note ?? existing.decision_note
      }
    }
  }
  return [...byId.values()]
}

/** Read at most MAX_LOG_BYTES from a workspace-relative log path; rejects traversal and symlinks. */
export function readBoundedLog(dataDir: string, relPath: string): string | undefined {
  if (!relPath || relPath.startsWith('/') || relPath.includes('\0') || relPath.includes('..')) return undefined
  const full = join(dataDir, relPath)
  try {
    const linkInfo = lstatSync(full)
    if (linkInfo.isSymbolicLink() || !linkInfo.isFile()) return undefined
    if (statSync(full).size > MAX_LOG_BYTES) return undefined
    const realData = realpathSync(dataDir)
    const realFull = realpathSync(full)
    if (!realFull.startsWith(realData + '/') && realFull !== realData) return undefined
    return readFileSync(realFull, 'utf8')
  } catch {
    return undefined
  }
}
