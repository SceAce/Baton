/**
 * Background auto-fingerprint cache.
 *
 * A solver session's "situation digest" is versioned by its content hash. A
 * 30s ticker only pre-warms the cache for states not seen before; it never
 * writes into the conversation. Callers get a snapshot through peek():
 *   - same digest hash as the cache  -> return cached snapshot (with age)
 *   - digest changed / no snapshot   -> synchronously refresh (single-flight)
 *   - timeout while refreshing       -> return the previous snapshot marked
 *                                       stale, never block the caller
 *
 * The timer is optional: correctness depends on digestHash equality, not on
 * when the last tick happened, so a peek that arrives "mid-interval" simply
 * takes the fresh-compute path.
 */
import { createHash } from 'node:crypto'
import type { FingerprintCandidate, FingerprintResult } from '../types.ts'

export const DEFAULT_AUTO_INTERVAL_MS = 30_000
// Local-model queries on CPU take ~2-2.6s; 1.5s made every fresh peek stale.
// 4s keeps the cache useful while still bounding the synchronous fallback.
export const DEFAULT_PEEK_TIMEOUT_MS = 4_000
/** Must fit goal + two observations + hypothesis without silently dropping the newest evidence. */
export const DEFAULT_DIGEST_MAX_CHARS = 800
export const DIGEST_GOAL_MAX_CHARS = 120
export const DIGEST_OBSERVATION_MAX_CHARS = 150
export const DIGEST_OBSERVATION_LIMIT = 2
export const DIGEST_HYPOTHESIS_MAX_CHARS = 200

export interface FingerprintAutoDeps {
  match: (digest: string) => Promise<FingerprintResult>
  now?: () => number
  intervalMs?: number
  peekTimeoutMs?: number
  digestMaxChars?: number
}

export interface AutoState {
  seq: number
  digest: string
  digestHash: string
}

export interface AutoSnapshot {
  seq: number
  digest: string
  digestHash: string
  result: FingerprintResult
  producedAt: number
}

export type AutoPeekSource = 'cache' | 'fresh' | 'stale' | 'none'

export interface AutoPeekResult {
  source: AutoPeekSource
  stale: boolean
  age_ms: number | null
  digest_hash: string | null
  /** The normalized situation digest that produced this snapshot. */
  digest: string | null
  status: FingerprintResult['status'] | 'no_state'
  candidates: FingerprintCandidate[]
  error?: string
}

export function normalizeAutoDigest(digest: string, maxChars = DEFAULT_DIGEST_MAX_CHARS): string {
  return (digest ?? '').replace(/\s+/g, ' ').trim().slice(0, Math.max(1, maxChars))
}

export function autoDigestHash(digest: string): string {
  return createHash('sha256').update(digest, 'utf8').digest('hex')
}

export class FingerprintAutoCache {
  private readonly match: (digest: string) => Promise<FingerprintResult>
  private readonly now: () => number
  private readonly intervalMs: number
  private readonly peekTimeoutMs: number
  private readonly digestMaxChars: number
  private readonly states = new Map<string, AutoState>()
  private readonly snapshots = new Map<string, AutoSnapshot>()
  private readonly inflight = new Map<string, Promise<AutoSnapshot>>()
  private timer: ReturnType<typeof setInterval> | undefined
  private disposed = false

  constructor(deps: FingerprintAutoDeps) {
    this.match = deps.match
    this.now = deps.now ?? (() => Date.now())
    this.intervalMs = Math.max(1, deps.intervalMs ?? DEFAULT_AUTO_INTERVAL_MS)
    this.peekTimeoutMs = Math.max(1, deps.peekTimeoutMs ?? DEFAULT_PEEK_TIMEOUT_MS)
    this.digestMaxChars = Math.max(1, deps.digestMaxChars ?? DEFAULT_DIGEST_MAX_CHARS)
  }

  /** Record the latest situation digest for one session (called from session/event). */
  setState(sessionId: string, seq: number, digest: string): AutoState {
    const normalized = normalizeAutoDigest(digest, this.digestMaxChars)
    const state: AutoState = {
      seq,
      digest: normalized,
      digestHash: autoDigestHash(normalized),
    }
    this.states.set(sessionId, state)
    return state
  }

  getState(sessionId: string): AutoState | undefined {
    return this.states.get(sessionId)
  }

  /** Start the 30s background pre-warm ticker. `ticks` returns once a round is done. */
  startTicker(): void {
    if (this.timer || this.disposed) return
    this.timer = setInterval(() => {
      void this.tick()
    }, this.intervalMs)
    // Don't keep a Node process (including the unit-test runner) alive just
    // because an auto fingerprint ticker exists.
    ;(this.timer as unknown as { unref?: () => void }).unref?.()
  }

  stopTicker(): void {
    if (this.timer) clearInterval(this.timer)
    this.timer = undefined
  }

  dispose(): void {
    this.disposed = true
    this.stopTicker()
    this.states.clear()
    this.snapshots.clear()
    this.inflight.clear()
  }

  /** One pre-warm round: only sessions whose digest changed since the snapshot. */
  async tick(): Promise<void> {
    if (this.disposed) return
    const jobs: Promise<unknown>[] = []
    for (const [sessionId, state] of this.states) {
      if (this.snapshots.get(sessionId)?.digestHash === state.digestHash) continue
      if (this.inflight.has(sessionId)) continue
      jobs.push(this.startRefresh(sessionId, state).catch(() => undefined))
    }
    await Promise.all(jobs)
  }

  private startRefresh(sessionId: string, state: AutoState): Promise<AutoSnapshot> {
    const existing = this.inflight.get(sessionId)
    if (existing) return existing
    const promise = this.match(state.digest)
      .then(result => {
        const snap: AutoSnapshot = {
          seq: state.seq,
          digest: state.digest,
          digestHash: state.digestHash,
          result,
          producedAt: this.now(),
        }
        this.snapshots.set(sessionId, snap)
        return snap
      })
      .finally(() => {
        if (this.inflight.get(sessionId) === promise) this.inflight.delete(sessionId)
      })
    this.inflight.set(sessionId, promise)
    return promise
  }

  /**
   * Called when a solver asks for the latest fingerprint result.
   * Never waits more than peekTimeoutMs for a fresh computation.
   */
  async peek(sessionId: string): Promise<AutoPeekResult> {
    const state = this.states.get(sessionId)
    if (!state) {
      return { source: 'none', stale: false, age_ms: null, digest_hash: null, digest: null, status: 'no_state', candidates: [] }
    }
    const snap = this.snapshots.get(sessionId)
    if (snap && snap.digestHash === state.digestHash) {
      return this.fromSnapshot(snap, 'cache')
    }

    const refresh = this.startRefresh(sessionId, state)
    try {
      const fresh = await this.withTimeout(refresh, this.peekTimeoutMs)
      if (fresh.digestHash === state.digestHash) return this.fromSnapshot(fresh, 'fresh')
      // State changed while refreshing: fall through to the stale/fallback path.
    } catch (error) {
      if (snap) return { ...this.fromSnapshot(snap, 'stale'), stale: true, error: String((error as Error)?.message ?? error) }
      return {
        source: 'none', stale: false, age_ms: null, digest_hash: state.digestHash, digest: state.digest,
        status: 'error', candidates: [], error: String((error as Error)?.message ?? error),
      }
    }
    if (snap) return { ...this.fromSnapshot(snap, 'stale'), stale: true }
    return { source: 'none', stale: false, age_ms: null, digest_hash: state.digestHash, digest: state.digest, status: 'no_state', candidates: [] }
  }

  private fromSnapshot(snap: AutoSnapshot, source: AutoPeekSource): AutoPeekResult {
    return {
      source,
      stale: source === 'stale',
      age_ms: Math.max(0, this.now() - snap.producedAt),
      digest_hash: snap.digestHash,
      digest: snap.digest,
      status: snap.result.status,
      candidates: snap.result.candidates,
    }
  }

  private async withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
    let timer: ReturnType<typeof setTimeout> | undefined
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(new Error(`auto fingerprint timeout after ${ms}ms`)), ms)
    })
    try {
      return await Promise.race([promise, timeout])
    } finally {
      if (timer) clearTimeout(timer)
    }
  }
}

/** Build a compact, deterministic situation digest from the latest evidence. */
export function buildSituationDigest(parts: {
  goal?: string
  observations?: string[]
  hypothesis?: string
}): string {
  const out: string[] = []
  const goal = parts.goal?.trim()
  if (goal) out.push(`[目标] ${goal.slice(0, DIGEST_GOAL_MAX_CHARS)}`)
  const observations = (parts.observations ?? [])
    .map(item => item.trim())
    .filter(Boolean)
    .slice(-DIGEST_OBSERVATION_LIMIT)
  if (observations.length) {
    out.push(`[观察] ${observations.map(item => item.slice(0, DIGEST_OBSERVATION_MAX_CHARS)).join(' | ')}`)
  }
  const hypothesis = parts.hypothesis?.trim()
  // The latest hypothesis is usually the most actionable signal; keep its
  // tail (where the newest reasoning sits) rather than the oldest prefix.
  if (hypothesis) out.push(`[假设] ${hypothesis.slice(-DIGEST_HYPOTHESIS_MAX_CHARS)}`)
  return normalizeAutoDigest(out.join('\n'))
}
