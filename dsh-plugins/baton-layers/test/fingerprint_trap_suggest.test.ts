import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { FingerprintService } from '../src/fingerprint/index.ts'
import {
  collectMaterialEvidence,
  detectTrapDomain,
  detectTrapSymptoms,
  mergeTrapQuery,
  selectTrapCandidates,
  suggestTrapQuery,
  trapConfigFor,
  trapTimeoutMs,
  TRAP_DOMAIN_QUERIES,
  TRAP_MAX_CANDIDATES,
  TRAP_POOL_SIZE,
} from '../src/fingerprint/trap_suggest.ts'
import { defaultSharePolicy, makeSharePolicy } from '../src/privacy.ts'
import type { FingerprintCandidate, FingerprintConfig } from '../src/types.ts'

function writeJsonl(path: string, entries: unknown[]): void {
  writeFileSync(path, `${entries.map(entry => JSON.stringify(entry)).join('\n')}\n`)
}

function kbCard(
  id: string,
  summary: string,
  keywords: string[],
  extra: Record<string, unknown> = {},
): Record<string, unknown> {
  return {
    id,
    title: `Title ${id}`,
    summary,
    source: `https://example.invalid/${id}`,
    keywords,
    excerpt: summary,
    ...extra,
  }
}

const TRAP_CRYPTO = 'tech:trap-crypto-oracle-encoding'
const TRAP_FALSE_NEGATIVE = 'tech:trap-false-negative-checklist'
const TRAP_PWN = 'tech:trap-pwn-triage'
const LEGACY_RSA_1 = 'tech:rsa-legacy-1'
const LEGACY_RSA_2 = 'tech:rsa-legacy-2'
const LEGACY_RSA_3 = 'tech:rsa-legacy-3'
const LEGACY_RET2TEXT = 'tech:pwn-ret2text'

/** Crypto KB where the evidence query ranks three legacy cards above the traps. */
function cryptoKbCards(): Record<string, unknown>[] {
  return [
    kbCard(LEGACY_RSA_1, 'LegacyRsaDoc1 RSA 小指数 共模', ['RSA', '小指数'], { tech_kind: 'technique' }),
    kbCard(LEGACY_RSA_2, 'LegacyRsaDoc2 RSA 常见攻击', ['RSA', '共模'], { tech_kind: 'technique' }),
    kbCard(LEGACY_RSA_3, 'LegacyRsaDoc3 Wiener 小私钥', ['RSA', 'Wiener'], { tech_kind: 'technique' }),
    kbCard(
      TRAP_CRYPTO,
      'TrapCryptoDoc padding oracle 填充 oracle nonce 复用 编码 小指数 工具没有结果',
      ['padding oracle', '填充 oracle', 'nonce', '小指数', '工具没有结果'],
      {
        tech_kind: 'trap',
        when: 'Crypto 题没有回显或疑似 oracle 时',
        steps: ['先看原始字节', '多次采样 oracle 响应', '复核 nonce/填充边界'],
        commands: ['python3 -c "print(bytes.fromhex(chr(0x666c6167)))"'],
        trap_tags: ['encoding', 'oracle', 'padding'],
        difficulty: 'hard',
        evidence_wp: ['wp:demo-crypto'],
        review_status: 'reviewed',
      },
    ),
    kbCard(
      TRAP_FALSE_NEGATIVE,
      'TrapFalseNegDoc 负结果 工具默认过滤 空结果 二次核验',
      ['负结果', '工具默认过滤', '空结果', '二次核验'],
      {
        tech_kind: 'trap',
        when: '工具返回空结果时',
        steps: ['检查退出码', '正交复核'],
        trap_tags: ['false-negative'],
      },
    ),
  ]
}

const CRYPTO_INDEX = [
  { kb_id: LEGACY_RSA_1, model: 'local-m', vector: [1, 0, 0.02] },
  { kb_id: LEGACY_RSA_2, model: 'local-m', vector: [0.98, 0.02, 0] },
  { kb_id: LEGACY_RSA_3, model: 'local-m', vector: [0.95, 0.05, 0] },
  { kb_id: TRAP_CRYPTO, model: 'local-m', vector: [0, 1, 0] },
  { kb_id: TRAP_FALSE_NEGATIVE, model: 'local-m', vector: [0, 0.8, 0.2] },
]

/**
 * Deterministic mock embedding vectors:
 * - evidence query ("Dangerous RSA n e=3 c") -> legacy direction [1, 0, 0.05]
 * - symptom query ("padding oracle ... 证据线索: ...") -> trap direction [0.1, 1, 0]
 * - KB document texts are matched by their unique Doc markers.
 */
function cryptoVectors(text: string): number[] {
  if (text.includes('TrapCryptoDoc')) return [0, 1, 0]
  if (text.includes('TrapFalseNegDoc')) return [0, 0.8, 0.2]
  if (text.includes('LegacyRsaDoc1')) return [1, 0, 0.02]
  if (text.includes('LegacyRsaDoc2')) return [0.98, 0.02, 0]
  if (text.includes('LegacyRsaDoc3')) return [0.95, 0.05, 0]
  if (text.includes('padding oracle') || text.includes('工具没有结果')) return [0.1, 1, 0]
  if (text.includes('Dangerous RSA') || text.includes('e=3')) return [1, 0, 0.05]
  return [0, 0, 1]
}

/** Main retrieval already lands on the trap card for the evidence query. */
function cryptoTrapFirstVectors(text: string): number[] {
  if (text.includes('TrapCryptoDoc')) return [0, 1, 0]
  if (text.includes('TrapFalseNegDoc')) return [0, 0.8, 0.2]
  if (text.includes('LegacyRsaDoc1')) return [1, 0, 0.02]
  if (text.includes('LegacyRsaDoc2')) return [0.98, 0.02, 0]
  if (text.includes('LegacyRsaDoc3')) return [0.95, 0.05, 0]
  if (text.includes('Dangerous RSA') || text.includes('e=3')) return [0.1, 1, 0]
  return [0, 0, 1]
}

interface MockBehavior {
  statusFor?: (requestIndex: number) => number | undefined
  delayFor?: (requestIndex: number) => number | undefined
}

async function startEmbeddingMock(
  vectorFor: (text: string, requestIndex: number) => number[],
  behavior: MockBehavior = {},
): Promise<{
  url: string
  requests: Array<Record<string, unknown>>
  close: () => Promise<void>
}> {
  const requests: Array<Record<string, unknown>> = []
  let counter = -1
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    let raw = ''
    req.on('error', () => undefined)
    res.on('error', () => undefined)
    req.on('data', chunk => {
      raw += chunk
    })
    req.on('end', () => {
      counter += 1
      const requestIndex = counter
      const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {}
      requests.push(body)
      const inputs = Array.isArray(body.input) ? body.input.map(String) : [String(body.input)]
      const status = behavior.statusFor?.(requestIndex)
      const delay = behavior.delayFor?.(requestIndex) ?? 0
      const finish = (): void => {
        if (res.writableEnded || res.destroyed) return
        if (status !== undefined && status >= 400) {
          res.statusCode = status
          res.setHeader('content-type', 'application/json')
          res.end(JSON.stringify({ error: { message: 'mock failure' } }))
          return
        }
        const data = inputs.map((input, index) => ({
          index,
          embedding: vectorFor(input, requestIndex),
        }))
        res.setHeader('content-type', 'application/json')
        res.end(JSON.stringify({ data, usage: { prompt_tokens: 10, total_tokens: 10 } }))
      }
      if (delay > 0) setTimeout(finish, delay)
      else finish()
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (!address || typeof address === 'string') throw new Error('no address')
  return {
    url: `http://127.0.0.1:${address.port}/v1`,
    requests,
    close: () =>
      new Promise<void>(resolve => {
        server.closeAllConnections?.()
        server.close(() => resolve())
      }),
  }
}

function localModelConfig(
  kbPath: string,
  baseUrl: string,
  extra: Partial<FingerprintConfig> = {},
): FingerprintConfig {
  return {
    mode: 'local_model',
    base_url: baseUrl,
    model: 'local-m',
    timeout_secs: 30,
    kb_path: kbPath,
    min_score: 0.3,
    max_candidates: 3,
    fusion: false,
    kb_share_allowed: false,
    ...extra,
  }
}

function localConfig(kbPath: string, extra: Partial<FingerprintConfig> = {}): FingerprintConfig {
  return {
    mode: 'local',
    timeout_secs: 30,
    kb_path: kbPath,
    min_score: 0.5,
    max_candidates: 3,
    fusion: false,
    kb_share_allowed: false,
    ...extra,
  }
}

const EVIDENCE_PWN_QUERY = 'level0 checksec No RELRO No PIE callsystem vulnerable_function'
const EVIDENCE_RSA_QUERY = 'Dangerous RSA n e=3 c'

test('trap_suggest: evidence queries map to the right domain and symptom queries are recognized', () => {
  const cases: Array<[string, string, boolean]> = [
    [EVIDENCE_PWN_QUERY, 'pwn', true],
    [EVIDENCE_RSA_QUERY, 'crypto', true],
    ['voip pcap', 'forensics', true],
    ['pcap 流量 voip', 'forensics', true],
    ['ThinkPHP 6.0.0RC4 /www.zip', 'web', true],
    ['n=123 e=3 c=456', 'crypto', true],
    ['strings 找不到 flag', 'reverse', false],
    ['fuzz 扫不到 www.zip 备份 软404', 'web', false],
    ['checksec ldd 静态链接 误导 seccomp gdb 失败 工具说没有', 'pwn', false],
    ['padding oracle 没反应 编码 nonce 复用', 'crypto', false],
    ['zip 伪加密 没有结果', 'forensics', false],
    ['zsteg 没有结果', 'misc', false],
    ['UPX 脱壳 结果不对', 'reverse', false],
    ['obfusc 混淆 反汇编', 'reverse', true],
  ]
  for (const [query, domain, supplement] of cases) {
    const suggestion = suggestTrapQuery(query)
    assert.ok(suggestion, `expected domain for ${query}`)
    assert.equal(suggestion.domain, domain, query)
    assert.equal(suggestion.shouldSupplement, supplement, query)
    assert.equal(suggestion.query, TRAP_DOMAIN_QUERIES[domain as keyof typeof TRAP_DOMAIN_QUERIES])
    if (!supplement) assert.equal(suggestion.skipReason, 'symptom_present')
  }
  // No domain evidence -> nothing to supplement.
  assert.equal(suggestTrapQuery('alpha beta'), undefined)
  assert.equal(suggestTrapQuery('工具说没有'), undefined)
  assert.equal(suggestTrapQuery(''), undefined)
  assert.equal(
    (TRAP_DOMAIN_QUERIES as Record<string, string>).pwn.includes('checksec'),
    true,
  )
})

test('trap_suggest: evidence/symptom detectors and merge are bounded and stable', () => {
  assert.equal(detectTrapDomain('alpha beta'), undefined)
  assert.deepEqual(detectTrapSymptoms('fuzz 扫不到 www.zip 备份 软404').includes('soft-404'), true)
  assert.deepEqual(detectTrapSymptoms(EVIDENCE_PWN_QUERY), [])
  assert.deepEqual(detectTrapDomain(EVIDENCE_PWN_QUERY)?.evidence.includes('checksec'), true)

  const merged = mergeTrapQuery(TRAP_DOMAIN_QUERIES.crypto, EVIDENCE_RSA_QUERY)
  assert.ok(merged.startsWith(TRAP_DOMAIN_QUERIES.crypto))
  assert.ok(merged.includes('证据线索: Dangerous RSA n e=3 c'))
  // Symptom terms stay first even when evidence is huge.
  const huge = `${'evidence '.repeat(200)}tail-marker`
  const bounded = mergeTrapQuery('symptom-first', huge)
  assert.ok(bounded.startsWith('symptom-first'))
  assert.ok(bounded.length < 400)
  assert.equal(bounded.includes('tail-marker'), false)
  assert.equal(mergeTrapQuery('symptom-only', '   '), 'symptom-only')

  const materialEvidence = collectMaterialEvidence({
    filename: 'level0',
    kind: 'elf',
    text: 'checksec shows No RELRO',
    probe: { notes: ['callsystem at 0x4011a6'], binary_strings: ['vulnerable_function'], extension: 'bin' },
    local_text: 'secret-content-marker',
    share_allowed: false,
  })
  assert.ok(materialEvidence.includes('checksec shows No RELRO'))
  assert.ok(materialEvidence.includes('callsystem at 0x4011a6'))
  assert.ok(materialEvidence.includes('vulnerable_function'))
  assert.ok(materialEvidence.includes('level0'))
  assert.equal(materialEvidence.includes('secret-content-marker'), false)
  const withContent = collectMaterialEvidence(
    { filename: 'x.bin', kind: 'binary', local_text: 'secret-content-marker', share_allowed: true },
    { includeContent: true },
  )
  assert.ok(withContent.includes('secret-content-marker'))
  assert.equal(suggestTrapQuery(materialEvidence)?.domain, 'pwn')
})

test('trap_suggest: trap selection filters, dedupes, excludes primary ids and caps at top 3', () => {
  const make = (kbId: string, score: number, kind?: string): FingerprintCandidate => ({
    kb_id: kbId,
    title: kbId,
    score,
    source: 'https://example.invalid',
    excerpt: kbId,
    matched_fields: ['local-model'],
    ...(kind ? { tech_kind: kind } : {}),
  })
  const candidates = [
    make('legacy', 0.99, 'technique'),
    make('trap-a', 0.5, 'trap'),
    make('trap-b', 0.9, 'trap'),
    make('trap-b', 0.9, 'trap'),
    make('trap-c', 0.7, 'trap'),
    make('trap-d', 0.6, 'trap'),
    make('trap-main', 0.98, 'trap'),
  ]
  const selected = selectTrapCandidates(candidates, { excludeIds: ['trap-main'], limit: TRAP_MAX_CANDIDATES })
  assert.deepEqual(selected.map(c => c.kb_id), ['trap-b', 'trap-c', 'trap-d'])
  assert.equal(selected.every(c => c.tech_kind === 'trap'), true)
  assert.deepEqual(selectTrapCandidates(candidates, { limit: 2 }).map(c => c.kb_id), ['trap-main', 'trap-b'])
  assert.deepEqual(selectTrapCandidates([make('legacy', 0.9, 'technique')]), [])
})

test('trap_suggest: timeout and config helpers bound the supplementary call', () => {
  assert.equal(trapTimeoutMs({ timeout_secs: 30 }), 8000)
  assert.equal(trapTimeoutMs({ timeout_secs: 2 }), 2000)
  assert.equal(trapTimeoutMs({ timeout_secs: 30, trap_timeout_ms: 120 }), 120)
  assert.equal(trapTimeoutMs({ timeout_secs: 1, trap_timeout_ms: 60_000 }), 8000)
  const config: FingerprintConfig = {
    mode: 'local',
    timeout_secs: 30,
    kb_path: 'kb.jsonl',
    min_score: 0.3,
    max_candidates: 3,
    fusion: false,
    kb_share_allowed: false,
  }
  const trapConfig = trapConfigFor(config, 500)
  assert.equal(trapConfig.max_candidates, Math.max(3, TRAP_POOL_SIZE))
  assert.equal(trapConfig.timeout_secs, 1)
  assert.equal(config.max_candidates, 3, 'original config is not mutated')
})

test('trap supplement local keyword: evidence query fills trap_candidates without touching the primary ranking', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-local-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, [
      kbCard(LEGACY_RET2TEXT, 'ret2text checksec callsystem', ['checksec', 'No RELRO', 'callsystem', 'PIE'], {
        tech_kind: 'technique',
      }),
      kbCard(
        TRAP_PWN,
        'Pwn 分诊陷阱 checksec ldd 静态链接 seccomp gdb 工具说没有',
        ['checksec', 'ldd', '静态链接', 'seccomp', 'gdb', '工具说没有'],
        {
          tech_kind: 'trap',
          when: 'Pwn 二进制保护判断不确定时',
          steps: ['用 readelf 复核', '检查是否静态链接', 'gdb/ROPgadget 失败不等于没有解'],
          commands: ['readelf -h ./chall', 'checksec --file=./chall'],
          trap_tags: ['binary-triage', 'static-link'],
          evidence_wp: ['wp:demo-pwn'],
        },
      ),
    ])
    const policy = defaultSharePolicy()
    const enabled = new FingerprintService(localConfig(kbPath))
    const disabled = new FingerprintService(localConfig(kbPath, { trap_supplement: false }))

    const off = await disabled.matchText(EVIDENCE_PWN_QUERY, policy)
    const on = await enabled.matchText(EVIDENCE_PWN_QUERY, policy)
    assert.equal(off.status, 'ok')
    assert.equal(off.candidates[0]?.kb_id, LEGACY_RET2TEXT)
    assert.equal(off.trap_candidates, undefined)
    assert.equal(off.trap_query, undefined)

    // Primary ranking is byte-for-byte identical.
    assert.deepEqual(on.candidates, off.candidates)
    assert.equal(on.status, off.status)
    assert.equal(on.backend, 'local-keyword')
    assert.equal(on.external_calls, 0)
    assert.equal(on.trap_query, TRAP_DOMAIN_QUERIES.pwn)
    assert.equal(on.trap_candidates?.length, 1)
    const trap = on.trap_candidates?.[0]
    assert.equal(trap?.kb_id, TRAP_PWN)
    assert.equal(trap?.tech_kind, 'trap')
    // Card details are attached (same helper as primary candidates).
    assert.equal(trap?.when, 'Pwn 二进制保护判断不确定时')
    assert.equal(trap?.steps?.length, 3)
    assert.equal(trap?.trap_tags?.[0], 'binary-triage')
    assert.equal(trap?.commands?.length, 2)
    assert.deepEqual(trap?.evidence_wp, ['wp:demo-pwn'])

    // Per-call option false keeps the legacy single-pass shape (no trap fields).
    const offByOption = await enabled.matchText(EVIDENCE_PWN_QUERY, policy, { trapSupplement: false })
    assert.deepEqual(offByOption.candidates, off.candidates)
    assert.equal('trap_candidates' in offByOption, false)
    assert.equal('trap_query' in offByOption, false)

    // Symptom-shaped query: no supplement (trap_query is still suggested).
    const symptom = await enabled.matchText('fuzz 扫不到 www.zip 备份 软404', policy)
    assert.equal(symptom.status, 'no_match')
    assert.equal(symptom.trap_candidates, undefined)
    assert.equal(symptom.trap_query, TRAP_DOMAIN_QUERIES.web)
    assert.deepEqual(symptom.candidates, [])

    // Primary result already contains the trap card -> no supplement duplicate.
    const alreadyTrap = await enabled.matchText('checksec ldd 静态链接 seccomp gdb 工具说没有', policy)
    assert.equal(alreadyTrap.candidates[0]?.kb_id, TRAP_PWN)
    assert.equal(alreadyTrap.trap_candidates, undefined)
    assert.equal(alreadyTrap.trap_query, TRAP_DOMAIN_QUERIES.pwn)

    // Primary no_match is not a failure: the supplement may still add trap cards,
    // while status/candidates keep describing the primary retrieval.
    const noMatch = await enabled.matchText('checksec', policy)
    assert.equal(noMatch.status, 'no_match')
    assert.deepEqual(noMatch.candidates, [])
    assert.equal(noMatch.trap_query, TRAP_DOMAIN_QUERIES.pwn)
    assert.deepEqual(noMatch.trap_candidates?.map(c => c.kb_id), [TRAP_PWN])

    // matchMaterial derives evidence from probe notes / text and keeps material ids.
    const material = await enabled.matchMaterial(
      {
        filename: 'level0',
        material_id: 'mat-local-1',
        kind: 'elf',
        text: 'checksec No RELRO callsystem',
        probe: { notes: ['No PIE'] },
      },
      policy,
    )
    const materialOff = await disabled.matchMaterial(
      {
        filename: 'level0',
        material_id: 'mat-local-1',
        kind: 'elf',
        text: 'checksec No RELRO callsystem',
        probe: { notes: ['No PIE'] },
      },
      policy,
    )
    assert.deepEqual(material.candidates, materialOff.candidates)
    assert.equal(material.trap_query, TRAP_DOMAIN_QUERIES.pwn)
    assert.deepEqual(material.trap_candidates?.map(c => c.kb_id), [TRAP_PWN])
    assert.equal(material.trap_candidates?.[0]?.material_version_id, 'mat-local-1')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement local_model: one extra semantic call, primary candidates unchanged', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-lm-'))
  const mock = await startEmbeddingMock(cryptoVectors)
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const policy = defaultSharePolicy()
    const config = localModelConfig(kbPath, mock.url, { index_path: indexPath })
    const enabled = new FingerprintService(config)
    const disabled = new FingerprintService({ ...config, trap_supplement: false })

    const off = await disabled.matchText(EVIDENCE_RSA_QUERY, policy)
    assert.equal(off.status, 'ok')
    assert.equal(off.candidates.length, 3)
    assert.equal(off.candidates.every(c => c.tech_kind !== 'trap'), true)
    assert.equal(off.external_calls, 1)
    assert.equal(mock.requests.length, 1)
    assert.equal(off.trap_candidates, undefined)
    assert.equal(off.trap_query, undefined)

    const requestsBeforeSupplement = mock.requests.length
    const on = await enabled.matchText(EVIDENCE_RSA_QUERY, policy)
    assert.equal(on.status, 'ok')
    // Primary candidates are untouched (same order, same scores, same fields).
    assert.deepEqual(on.candidates, off.candidates)
    assert.equal(on.external_calls, 2)
    // Exactly one additional semantic call for the trap supplement.
    assert.equal(mock.requests.length, requestsBeforeSupplement + 2)
    // The second request merges the symptom query with the original evidence.
    const secondQuery = (mock.requests.at(-1)?.input as string[])[0] ?? ''
    assert.ok(secondQuery.startsWith(TRAP_DOMAIN_QUERIES.crypto))
    assert.ok(secondQuery.includes('证据线索: Dangerous RSA n e=3 c'))
    assert.equal(on.trap_query, TRAP_DOMAIN_QUERIES.crypto)
    assert.deepEqual(on.trap_candidates?.map(c => c.kb_id), [TRAP_CRYPTO, TRAP_FALSE_NEGATIVE])
    assert.equal(on.trap_candidates?.every(c => c.tech_kind === 'trap'), true)
    assert.ok((on.trap_candidates?.[0]?.score ?? 0) > (on.trap_candidates?.[1]?.score ?? 0))
    // Card details attached, usage/calls account for both calls.
    assert.equal(on.trap_candidates?.[0]?.when, 'Crypto 题没有回显或疑似 oracle 时')
    assert.equal(on.trap_candidates?.[0]?.steps?.length, 3)
    assert.equal(on.usage?.calls, 2)
    assert.equal(on.usage?.prompt_tokens, 20)

    // Private markers are redacted from both the main and supplementary queries.
    const privatePolicy = makeSharePolicy(['PRIVATE_MARKER'])
    await enabled.matchText(`${EVIDENCE_RSA_QUERY} PRIVATE_MARKER`, privatePolicy)
    const privateTrapQuery = (mock.requests.at(-1)?.input as string[])[0] ?? ''
    assert.equal(privateTrapQuery.includes('PRIVATE_MARKER'), false)
    assert.ok(privateTrapQuery.includes('[REDACTED_PRIVATE]'))
    assert.ok(privateTrapQuery.startsWith(TRAP_DOMAIN_QUERIES.crypto))

    // matchMaterial (evidence in `text`) also gets trap candidates + material id.
    const materialOn = await enabled.matchMaterial(
      { filename: 'rsa.txt', material_id: 'mat-1', kind: 'text', text: EVIDENCE_RSA_QUERY },
      policy,
    )
    const materialOff = await disabled.matchMaterial(
      { filename: 'rsa.txt', material_id: 'mat-1', kind: 'text', text: EVIDENCE_RSA_QUERY },
      policy,
    )
    assert.deepEqual(materialOn.candidates, materialOff.candidates)
    assert.equal(materialOn.trap_query, TRAP_DOMAIN_QUERIES.crypto)
    assert.deepEqual(materialOn.trap_candidates?.map(c => c.kb_id), [TRAP_CRYPTO, TRAP_FALSE_NEGATIVE])
    assert.equal(materialOn.trap_candidates?.[0]?.material_version_id, 'mat-1')
  } finally {
    await mock.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement embedding mode: one extra batched call and no primary change', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-emb-'))
  const mock = await startEmbeddingMock(cryptoVectors)
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const policy = defaultSharePolicy()
    const config: FingerprintConfig = {
      mode: 'embedding',
      base_url: mock.url,
      model: 'embed-test',
      timeout_secs: 30,
      kb_path: kbPath,
      min_score: 0.3,
      max_candidates: 3,
      fusion: false,
      kb_share_allowed: true,
    }
    const enabled = new FingerprintService(config)
    const disabled = new FingerprintService({ ...config, trap_supplement: false })

    const off = await disabled.matchText(EVIDENCE_RSA_QUERY, policy)
    assert.equal(off.status, 'ok')
    assert.equal(off.external_calls, 1)
    assert.equal(mock.requests.length, 1)
    const requestsBeforeSupplement = mock.requests.length
    const on = await enabled.matchText(EVIDENCE_RSA_QUERY, policy)
    assert.deepEqual(on.candidates, off.candidates)
    assert.equal(on.external_calls, 2)
    // Main call + one batched supplementary call.
    assert.equal(mock.requests.length, requestsBeforeSupplement + 2)
    assert.equal(on.trap_query, TRAP_DOMAIN_QUERIES.crypto)
    assert.deepEqual(on.trap_candidates?.map(c => c.kb_id), [TRAP_CRYPTO, TRAP_FALSE_NEGATIVE])
    const secondInputs = mock.requests.at(-1)?.input as string[]
    assert.ok(secondInputs[0]?.startsWith(TRAP_DOMAIN_QUERIES.crypto))
    assert.ok(secondInputs[0]?.includes('Dangerous RSA n e=3 c'))
    assert.ok(secondInputs.some(value => value.includes('TrapCryptoDoc')))
  } finally {
    await mock.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement: symptom query and trap-first primary skip the extra call', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-skip-'))
  const mock = await startEmbeddingMock(cryptoVectors)
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const policy = defaultSharePolicy()
    const service = new FingerprintService(localModelConfig(kbPath, mock.url, { index_path: indexPath }))

    // Obvious symptom + web domain -> no extra embedding call.
    const symptom = await service.matchText('fuzz 扫不到 www.zip 备份 软404', policy)
    assert.equal(mock.requests.length, 1)
    assert.equal(symptom.trap_query, TRAP_DOMAIN_QUERIES.web)
    assert.equal(symptom.trap_candidates, undefined)
    assert.equal(symptom.external_calls, 1)

    // Evidence query whose primary candidates already contain a trap card ->
    // no second retrieval and no duplicate trap_candidates.
    const mockTrapFirst = await startEmbeddingMock(cryptoTrapFirstVectors)
    try {
      const trapFirst = new FingerprintService(
        localModelConfig(kbPath, mockTrapFirst.url, { index_path: indexPath }),
      )
      const result = await trapFirst.matchText(EVIDENCE_RSA_QUERY, policy)
      assert.equal(mockTrapFirst.requests.length, 1)
      assert.ok(result.candidates.some(c => c.tech_kind === 'trap'))
      assert.equal(result.trap_candidates, undefined)
      assert.equal(result.trap_query, TRAP_DOMAIN_QUERIES.crypto)
      assert.equal(result.external_calls, 1)
    } finally {
      await mockTrapFirst.close()
    }
  } finally {
    await mock.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement: main error or timeout never triggers the second call', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-fail-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const policy = defaultSharePolicy()

    const errorMock = await startEmbeddingMock(cryptoVectors, { statusFor: () => 500 })
    try {
      const service = new FingerprintService(localModelConfig(kbPath, errorMock.url, { index_path: indexPath }))
      const failed = await service.matchText(EVIDENCE_RSA_QUERY, policy)
      assert.equal(failed.status, 'error')
      assert.equal(errorMock.requests.length, 1)
      assert.equal(failed.trap_candidates, undefined)
      assert.equal(failed.trap_query, undefined)
    } finally {
      await errorMock.close()
    }

    const slowMock = await startEmbeddingMock(cryptoVectors, { delayFor: () => 1_300 })
    try {
      const service = new FingerprintService(
        localModelConfig(kbPath, slowMock.url, { index_path: indexPath, timeout_secs: 1 }),
      )
      const timedOut = await service.matchText(EVIDENCE_RSA_QUERY, policy)
      assert.equal(timedOut.status, 'timeout')
      assert.equal(slowMock.requests.length, 1)
      assert.equal(timedOut.trap_candidates, undefined)
      assert.equal(timedOut.trap_query, undefined)
    } finally {
      await slowMock.close()
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement: a failing or slow second call is contained and leaves the primary result intact', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-second-fail-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const policy = defaultSharePolicy()

    // Baseline (no supplement) for the same query.
    const baseMock = await startEmbeddingMock(cryptoVectors)
    let baseline: Awaited<ReturnType<FingerprintService['matchText']>>
    try {
      const baselineService = new FingerprintService(
        localModelConfig(kbPath, baseMock.url, { index_path: indexPath, trap_supplement: false }),
      )
      baseline = await baselineService.matchText(EVIDENCE_RSA_QUERY, policy)
    } finally {
      await baseMock.close()
    }
    assert.equal(baseline.status, 'ok')
    assert.equal(baseline.candidates.length, 3)

    // Second call returns HTTP 500 -> ignored, primary result stays clean.
    const errorMock = await startEmbeddingMock(cryptoVectors, {
      statusFor: requestIndex => (requestIndex === 1 ? 500 : undefined),
    })
    try {
      const service = new FingerprintService(localModelConfig(kbPath, errorMock.url, { index_path: indexPath }))
      const result = await service.matchText(EVIDENCE_RSA_QUERY, policy)
      assert.equal(errorMock.requests.length, 2)
      assert.equal(result.status, 'ok')
      assert.deepEqual(result.candidates, baseline.candidates)
      assert.equal(result.error, undefined)
      assert.equal(result.trap_candidates, undefined)
      assert.equal(result.trap_query, TRAP_DOMAIN_QUERIES.crypto)
      assert.equal(result.external_calls, 1)
      assert.equal(result.usage?.calls, 1)
    } finally {
      await errorMock.close()
    }

    // Second call hangs -> bounded by trap_timeout_ms, primary result still intact.
    const slowMock = await startEmbeddingMock(cryptoVectors, {
      delayFor: requestIndex => (requestIndex === 1 ? 400 : undefined),
    })
    try {
      const service = new FingerprintService(
        localModelConfig(kbPath, slowMock.url, {
          index_path: indexPath,
          trap_timeout_ms: 80,
        }),
      )
      const result = await service.matchText(EVIDENCE_RSA_QUERY, policy)
      assert.equal(slowMock.requests.length, 2)
      assert.equal(result.status, 'ok')
      assert.deepEqual(result.candidates, baseline.candidates)
      assert.equal(result.error, undefined)
      assert.equal(result.trap_candidates, undefined)
      assert.equal(result.trap_query, TRAP_DOMAIN_QUERIES.crypto)
      assert.equal(result.external_calls, 1)
    } finally {
      await slowMock.close()
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement: disabled config restores the legacy single-call shape', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-off-'))
  const mock = await startEmbeddingMock(cryptoVectors)
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const service = new FingerprintService(
      localModelConfig(kbPath, mock.url, { index_path: indexPath, trap_supplement: false }),
    )
    const result = await service.matchText(EVIDENCE_RSA_QUERY, defaultSharePolicy())
    assert.equal(mock.requests.length, 1)
    assert.equal(result.external_calls, 1)
    assert.equal('trap_candidates' in result, false)
    assert.equal('trap_query' in result, false)
  } finally {
    await mock.close()
    rmSync(dir, { recursive: true, force: true })
  }
})

test('trap supplement: per-call trapSupplement:false skips the second request for text and material', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-trap-option-'))
  const mock = await startEmbeddingMock(cryptoVectors)
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, cryptoKbCards())
    const indexPath = join(dir, 'index.jsonl')
    writeJsonl(indexPath, CRYPTO_INDEX)
    const policy = defaultSharePolicy()
    const service = new FingerprintService(localModelConfig(kbPath, mock.url, { index_path: indexPath }))

    // Text path: one request per call, baseline shape and no trap fields.
    const off = await service.matchText(EVIDENCE_RSA_QUERY, policy, { trapSupplement: false })
    assert.equal(mock.requests.length, 1)
    assert.equal(off.status, 'ok')
    assert.equal(off.candidates.length, 3)
    assert.equal(off.external_calls, 1)
    assert.equal('trap_candidates' in off, false)
    assert.equal('trap_query' in off, false)

    const offAgain = await service.matchText(EVIDENCE_RSA_QUERY, policy, { trapSupplement: false })
    assert.equal(mock.requests.length, 2)
    assert.deepEqual(offAgain.candidates, off.candidates)
    assert.equal('trap_candidates' in offAgain, false)
    assert.equal('trap_query' in offAgain, false)

    // Material path: same single-call guarantee.
    const materialOff = await service.matchMaterial(
      { filename: 'rsa.txt', material_id: 'mat-opt', kind: 'text', text: EVIDENCE_RSA_QUERY },
      policy,
      { trapSupplement: false },
    )
    assert.equal(mock.requests.length, 3)
    assert.equal(materialOff.external_calls, 1)
    assert.equal('trap_candidates' in materialOff, false)
    assert.equal('trap_query' in materialOff, false)

    // Explicit true (or omitted) still runs exactly one supplemental call.
    const requestsBefore = mock.requests.length
    const on = await service.matchText(EVIDENCE_RSA_QUERY, policy, { trapSupplement: true })
    assert.equal(mock.requests.length, requestsBefore + 2)
    assert.equal(on.external_calls, 2)
    assert.equal(on.trap_query, TRAP_DOMAIN_QUERIES.crypto)
    assert.deepEqual(on.trap_candidates?.map(c => c.kb_id), [TRAP_CRYPTO, TRAP_FALSE_NEGATIVE])

    // A config-level kill switch still wins over a per-call true.
    const globallyOff = new FingerprintService(
      localModelConfig(kbPath, mock.url, { index_path: indexPath, trap_supplement: false }),
    )
    const beforeGlobal = mock.requests.length
    const globalOff = await globallyOff.matchText(EVIDENCE_RSA_QUERY, policy, { trapSupplement: true })
    assert.equal(mock.requests.length, beforeGlobal + 1)
    assert.equal('trap_candidates' in globalOff, false)
    assert.equal('trap_query' in globalOff, false)
  } finally {
    await mock.close()
    rmSync(dir, { recursive: true, force: true })
  }
})
