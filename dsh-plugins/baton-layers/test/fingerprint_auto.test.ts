import test from 'node:test'
import assert from 'node:assert/strict'
import {
  FingerprintAutoCache,
  autoDigestHash,
  buildSituationDigest,
  normalizeAutoDigest,
} from '../src/fingerprint/auto.ts'

function okResult(text: string) {
  return {
    status: 'ok' as const,
    candidates: [{
      kb_id: 'tech:test',
      title: text,
      score: 0.9,
      source: 'https://example.test',
      excerpt: text,
      matched_fields: ['local-model'],
    }],
    backend: 'local-model:test',
    duration_ms: 1,
    external_calls: 0,
  }
}

test('auto fingerprint: tick pre-warms only a new digest; peek returns cached with age', async () => {
  let calls = 0
  let now = 1_000
  const auto = new FingerprintAutoCache({
    match: async d => { calls += 1; return okResult(d) },
    now: () => now,
    intervalMs: 30_000,
    peekTimeoutMs: 50,
  })
  auto.setState('s1', 1, 'digest one')
  await auto.tick()
  assert.equal(calls, 1)
  await auto.tick() // unchanged digest -> no extra call
  assert.equal(calls, 1)

  now = 11_000
  const first = await auto.peek('s1')
  assert.equal(first.source, 'cache')
  assert.equal(first.age_ms, 10_000)
  assert.equal(first.candidates[0].title, 'digest one')
  assert.equal(calls, 1)

  // same digest, different seq -> still same snapshot (version is digest hash)
  auto.setState('s1', 2, 'digest one')
  const again = await auto.peek('s1')
  assert.equal(again.source, 'cache')
  assert.equal(again.digest_hash, autoDigestHash('digest one'))
})

test('auto fingerprint: changed digest on a mid-interval peek computes fresh without waiting for tick', async () => {
  const seen: string[] = []
  const auto = new FingerprintAutoCache({
    match: async d => { seen.push(d); return okResult(d) },
    now: () => 0,
    peekTimeoutMs: 50,
  })
  auto.setState('s1', 1, 'old evidence')
  await auto.tick()
  assert.deepEqual(seen, ['old evidence'])

  auto.setState('s1', 5, 'new evidence after tool result')
  const p = await auto.peek('s1')
  assert.equal(p.source, 'fresh')
  assert.equal(p.candidates[0].title, 'new evidence after tool result')
  assert.equal(seen.length, 2)

  // a later tick sees the fresh snapshot and does not recompute
  await auto.tick()
  assert.equal(seen.length, 2)
})

test('auto fingerprint: concurrent peeks share one in-flight compute', async () => {
  let calls = 0
  let resolve!: (v: any) => void
  const gate = new Promise<any>(r => { resolve = r })
  const auto = new FingerprintAutoCache({
    match: async d => { calls += 1; await gate; return okResult(d) },
    peekTimeoutMs: 200,
  })
  auto.setState('s1', 1, 'same')
  const a = auto.peek('s1')
  const b = auto.peek('s1')
  resolve(undefined)
  const [ra, rb] = await Promise.all([a, b])
  assert.equal(calls, 1)
  assert.equal(ra.source, 'fresh')
  assert.equal(rb.source, 'fresh')
})

test('auto fingerprint: peek timeout returns stale snapshot marked stale', async () => {
  let first = true
  const auto = new FingerprintAutoCache({
    match: async d => {
      if (first) { first = false; return okResult('old') }
      return await new Promise<any>(() => {}) // never resolves
    },
    peekTimeoutMs: 10,
  })
  auto.setState('s1', 1, 'old')
  await auto.tick()
  auto.setState('s1', 2, 'new')
  const r = await auto.peek('s1')
  assert.equal(r.source, 'stale')
  assert.equal(r.stale, true)
  assert.equal(r.candidates[0].title, 'old')
})

test('auto fingerprint: digest helpers are whitespace-stable and bounded', () => {
  const a = buildSituationDigest({ goal: ' get  flag ', observations: ['echo  x', ''], hypothesis: 'maybe' })
  assert.equal(a, normalizeAutoDigest(a))
  assert.ok(a.includes('[目标]'))
  assert.ok(a.length <= 400)
  assert.equal(normalizeAutoDigest('a   b\n c'), 'a b c')
})
