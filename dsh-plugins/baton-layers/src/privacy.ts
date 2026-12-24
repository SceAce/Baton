import type { SharePolicy } from './types.ts'

const CANDIDATE_TOKEN = '[REDACTED_CANDIDATE]'
const SECRET_TOKEN = '[REDACTED_SECRET]'
const PRIVATE_TOKEN = '[REDACTED_PRIVATE]'

const FLAG_RE = /[A-Za-z][A-Za-z0-9_]{1,31}\{[^{}\r\n]{1,240}\}/g

const SECRET_RES: RegExp[] = [
  /Bearer\s+[A-Za-z0-9._~+/=-]{8,}/gi,
  /sk-[A-Za-z0-9_-]{8,}/g,
  /sk-ant-[A-Za-z0-9_-]{8,}/g,
  /AKIA[0-9A-Z]{16}/g,
  /gh[pousr]_[A-Za-z0-9]{16,}/g,
  /xox[baprs]-[A-Za-z0-9-]{10,}/g,
  /\b(api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret[_-]?key|token|secret|password|passwd|pwd)\b\s*[:=]\s*["']?[^\s"',;]{4,}["']?/gi,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----/g,
]

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

/** Sanitize arbitrary untrusted text before external calls or logs (port of privacy.rs). */
export function sanitizeText(policy: SharePolicy | undefined, text: string): string {
  let out = text
  const markers = [...(policy?.private_markers ?? [])]
    .filter(marker => marker.trim().length >= 2)
    .sort((a, b) => b.length - a.length)
  for (const marker of markers) {
    out = out.split(marker).join(PRIVATE_TOKEN)
    if (Array.from(marker).length >= 3) {
      const re = new RegExp(escapeRegExp(marker), 'gi')
      out = out.replace(re, PRIVATE_TOKEN)
    }
  }
  for (const re of SECRET_RES) {
    re.lastIndex = 0
    out = out.replace(re, (...args) => {
      const match = args[0] as string
      const key = typeof args[1] === 'string' ? args[1] : undefined
      if (key && /^(api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret[_-]?key|token|secret|password|passwd|pwd)$/i.test(key)) {
        return match.replace(/[:=]\s*["']?[^\s"',;]{4,}["']?/, `=${SECRET_TOKEN}`)
      }
      return SECRET_TOKEN
    })
  }
  FLAG_RE.lastIndex = 0
  out = out.replace(FLAG_RE, CANDIDATE_TOKEN)
  return out
}

/** Sanitize a public search query: collapse whitespace and cap at 600 characters. */
export function sanitizeQuery(policy: SharePolicy | undefined, query: string): string {
  const sanitized = sanitizeText(policy, query)
  let cleaned = ''
  let lastSpace = false
  for (const ch of sanitized) {
    if (/\s|\p{Cc}/u.test(ch)) {
      if (!lastSpace) {
        cleaned += ' '
        lastSpace = true
      }
    } else {
      cleaned += ch
      lastSpace = false
    }
  }
  const trimmed = cleaned.trim()
  const chars = Array.from(trimmed)
  if (chars.length <= 600) return trimmed
  return `${chars.slice(0, 600).join('')} …`
}

export function defaultSharePolicy(): SharePolicy {
  return { private_markers: [], allow_target: true }
}

export function makeSharePolicy(privateMarkers: string[] = []): SharePolicy {
  return { private_markers: [...privateMarkers], allow_target: true }
}
