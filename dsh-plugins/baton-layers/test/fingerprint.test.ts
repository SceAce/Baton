import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { FingerprintService } from '../src/fingerprint/index.ts'
import type { FingerprintConfig } from '../src/types.ts'
import { loadKb, parseKbStr, containsKeyword, normalizeMatchText, scoreCandidates } from '../src/fingerprint/local.ts'
import {
  manifestCanonicalHash,
  resolveReference,
} from '../src/fingerprint/release.ts'
import { fuseCandidates } from '../src/fingerprint/fusion.ts'
import { defaultSharePolicy, makeSharePolicy } from '../src/privacy.ts'
import { canonicalJson, sha256Hex } from '../src/util.ts'
import type { KbReferenceView } from '../src/types.ts'

function kbEntry(id: string, opts: { summary: string; keywords: string[]; excerpt?: string }) {
  return {
    id,
    title: `Title ${id}`,
    summary: opts.summary,
    source: `https://example.invalid/${id}`,
    keywords: opts.keywords,
    excerpt: opts.excerpt ?? opts.summary,
  }
}

function writeJsonl(path: string, entries: unknown[]): void {
  writeFileSync(path, `${entries.map(entry => JSON.stringify(entry)).join('\n')}\n`)
}

function localConfig(kbPath: string, extra: Partial<FingerprintConfig> = {}): FingerprintConfig {
  return {
    mode: 'local',
    timeout_secs: 30,
    kb_path: kbPath,
    min_score: 0.28,
    max_candidates: 3,
    fusion: false,
    kb_share_allowed: false,
    ...extra,
  }
}

function writeReleasePackage(
  root: string,
  releaseId: string,
  entries: Array<{ id: string; summary: string; keywords: string[] }>,
  options: {
    approvedScope?: string
    setCurrent?: boolean
    externalShareAllowed?: boolean
    revoke?: string[]
    includeMeta?: boolean
  } = {},
): { releaseDir: string; kbPath: string; manifest: Record<string, unknown>; manifestHash: string } {
  const releaseDir = join(root, 'releases', releaseId)
  mkdirSync(releaseDir, { recursive: true })
  const lines = entries.map(entry => {
    const base = kbEntry(entry.id, { summary: entry.summary, keywords: entry.keywords })
    const withMeta = options.includeMeta === false
      ? base
      : {
          ...base,
          kb_meta: {
            catalog_id: 'cat-test',
            release_id: releaseId,
            revision: 1,
            content_sha256: sha256Hex(canonicalJson(base)),
          },
        }
    return JSON.stringify(withMeta)
  })
  const kbText = `${lines.join('\n')}\n`
  const kbPath = join(releaseDir, 'kb.jsonl')
  writeFileSync(kbPath, kbText)
  const kbSha = sha256Hex(Buffer.from(kbText, 'utf8'))
  const manifest: Record<string, unknown> = {
    release_id: releaseId,
    catalog_id: 'cat-test',
    kb_file: 'kb.jsonl',
    kb_sha256: kbSha,
    entries_count: entries.length,
    policy_version: 'p1',
    created_at: '2026-12-22T00:00:00Z',
    external_share_allowed: options.externalShareAllowed ?? false,
    files: [{ path: 'kb.jsonl', sha256: kbSha, bytes: Buffer.byteLength(kbText) }],
  }
  const manifestHash = sha256Hex(canonicalJson(manifest))
  manifest.manifest_sha256 = manifestHash
  writeFileSync(join(releaseDir, 'manifest.json'), JSON.stringify(manifest, null, 2))
  writeFileSync(
    join(releaseDir, 'APPROVED.json'),
    JSON.stringify({
      release_id: releaseId,
      manifest_sha256: manifestHash,
      approved_by: 'test-admin',
      approved_scope: options.approvedScope ?? 'local_reference',
    }),
  )
  if (options.setCurrent !== false) {
    writeFileSync(
      join(root, 'CURRENT'),
      JSON.stringify({ release_id: releaseId, manifest_sha256: manifestHash }),
    )
  }
  if (options.revoke) {
    writeFileSync(
      join(root, 'policy.json'),
      JSON.stringify({
        policy_version: 'p2',
        revoked_ids: options.revoke,
        external_share_allowed: true,
      }),
    )
  }
  return { releaseDir, kbPath, manifest, manifestHash }
}

async function startEmbeddingMock(
  vectorFor: (text: string, index: number) => number[],
): Promise<{ url: string; requests: Array<Record<string, unknown>>; close: () => Promise<void> }> {
  const requests: Array<Record<string, unknown>> = []
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    let raw = ''
    req.on('data', chunk => {
      raw += chunk
    })
    req.on('end', () => {
      const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {}
      requests.push(body)
      const inputs = Array.isArray(body.input) ? body.input : [body.input]
      const data = inputs.map((input, index) => ({
        index,
        embedding: vectorFor(String(input), index),
      }))
      res.setHeader('content-type', 'application/json')
      res.end(
        JSON.stringify({
          data,
          usage: { prompt_tokens: 10, total_tokens: 10 },
        }),
      )
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (!address || typeof address === 'string') throw new Error('no address')
  return {
    url: `http://127.0.0.1:${address.port}/v1`,
    requests,
    close: () => new Promise<void>(resolve => server.close(() => resolve())),
  }
}

test('fingerprint local: KB parser validates entries and duplicate ids', () => {
  const entries = parseKbStr(
    [
      JSON.stringify(kbEntry('a', { summary: 's', keywords: ['Alpha', 'alpha'] })),
      '',
      JSON.stringify(kbEntry('b', { summary: 's2', keywords: ['beta'] })),
    ].join('\n'),
  )
  assert.equal(entries.length, 2)
  assert.deepEqual(entries[0]?.keywords, ['Alpha'])
  assert.deepEqual(entries[0]?.normalized_keywords, ['alpha'])
  assert.throws(
    () => parseKbStr(`${JSON.stringify(kbEntry('a', { summary: 's', keywords: ['x'] }))}\n${JSON.stringify(kbEntry('a', { summary: 's', keywords: ['x'] }))}`),
    /重复/,
  )
  assert.throws(() => parseKbStr('{"id":"a"}'), /title/)
  assert.throws(() => parseKbStr('{"id":"a","title":"t","summary":"s","source":"s","keywords":[]}'), /keywords/)
})

test('fingerprint local: v2 card fields are parsed and forwarded on candidates', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-v2-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    const v2 = {
      ...kbEntry('trap-demo', {
        summary: 'fuzz 扫不到 www.zip 备份文件，软404 与二进制 200 的核查',
        keywords: ['www.zip', '软404', '备份文件', '二进制'],
        excerpt: '先取基线再扫描；不要用 -fl/-fw 过滤二进制。',
      }),
      schema_version: 2,
      when: '目录扫描无结果或全 200 时',
      steps: ['先取随机路径基线', '不要用 -fl 1 过滤 zip', '用 xxd 看 PK 魔数'],
      verify: ['xxd -l 4 /tmp/www.zip 输出 504b0304'],
      pitfalls: ['-fl 1 会误杀 1 行 1 词的 zip', 'gobuster 软404 默认 exit 1'],
      negative_result_checks: ['检查是否被 -fl/-fw 过滤', '检查是否非零退出/截断'],
      commands: ['curl -o /tmp/www.zip http://TARGET/www.zip && file /tmp/www.zip'],
      highlights: ['基线优先', '二进制响应单独保留'],
      trap_tags: ['soft-404', 'binary-200'],
      difficulty: 'hard',
      tech_kind: 'trap',
      evidence_wp: ['wp:demo-1'],
      review_status: 'reviewed',
      sources: [{ title: 'demo', url: 'https://example.invalid/demo' }, { title: 'demo2', url: 'https://example.invalid/demo2' }],
      tags: ['trap'],
      category: 'web',
      language: 'zh',
      license: 'see-sources',
      source_repo: 'curated',
      source_path: 'demo',
      source_commit: 'unspecified',
      generated_by: 'manual-curated',
      updated_at: '2026-12-26T00:00:00Z',
    }
    writeJsonl(kbPath, [v2])
    const parsed = parseKbStr(readFileSync(kbPath, 'utf8'))
    assert.equal(parsed[0]?.when, '目录扫描无结果或全 200 时')
    assert.equal(parsed[0]?.steps?.length, 3)
    assert.equal(parsed[0]?.pitfalls?.length, 2)
    assert.deepEqual(parsed[0]?.trap_tags, ['soft-404', 'binary-200'])
    assert.equal(parsed[0]?.difficulty, 'hard')
    assert.deepEqual(parsed[0]?.evidence_wp, ['wp:demo-1'])
    assert.equal(parsed[0]?.review_status, 'reviewed')

    const service = new FingerprintService(localConfig(kbPath))
    const result = await service.matchText('www.zip 备份文件 软404 二进制', defaultSharePolicy())
    const candidate = result.candidates[0]
    assert.equal(candidate?.kb_id, 'trap-demo')
    assert.equal(candidate?.when, '目录扫描无结果或全 200 时')
    assert.deepEqual(candidate?.steps?.slice(0, 1), ['先取随机路径基线'])
    assert.equal(candidate?.pitfalls?.length, 2)
    assert.equal(candidate?.negative_result_checks?.length, 2)
    assert.deepEqual(candidate?.trap_tags, ['soft-404', 'binary-200'])
    assert.deepEqual(candidate?.evidence_wp, ['wp:demo-1'])
    assert.equal(candidate?.verify?.length, 1)
    assert.equal(candidate?.commands?.length, 1)
    // highlights must not be silently hidden when they overlap steps.
    assert.ok(Array.isArray(candidate?.highlights) && candidate.highlights.length > 0)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint local: keyword matching respects ASCII word boundaries and CJK substrings', () => {
  assert.equal(containsKeyword(normalizeMatchText('self.txt'), 'elf'), false)
  assert.equal(containsKeyword(normalizeMatchText('chall.elf'), 'elf'), true)
  assert.equal(containsKeyword(normalizeMatchText('a zip archive'), 'zip'), true)
  assert.equal(containsKeyword(normalizeMatchText('这是压缩包'), '压缩包'), true)
  assert.equal(containsKeyword(normalizeMatchText('x86-64 binary'), 'x86-64'), true)
})

test('fingerprint local: material matching scores filename/kind/content and returns candidates', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-local-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, [
      kbEntry('rev-elf', { summary: 'ELF reverse', keywords: ['elf', '逆向', 'x86-64'] }),
      kbEntry('misc-zip', { summary: 'ZIP archive', keywords: ['zip', '压缩包'] }),
    ])
    const service = new FingerprintService(localConfig(kbPath))
    const result = await service.matchMaterial(
      {
        filename: 'chall.elf',
        material_id: 'mat-1',
        kind: 'elf',
        probe: {
          filename: 'chall.elf',
          mime: 'application/x-executable',
          elf: { class: 'ELF64', endianness: 'little', elf_type: 'ET_EXEC', machine: 'x86-64' },
        },
      },
      defaultSharePolicy(),
    )
    assert.equal(result.status, 'ok')
    assert.equal(result.backend, 'local-keyword')
    assert.equal(result.external_calls, 0)
    assert.equal(result.candidates[0]?.kb_id, 'rev-elf')
    assert.equal(result.candidates[0]?.material_version_id, 'mat-1')
    assert.ok(result.candidates[0]?.matched_fields.includes('filename'))
    assert.ok(result.candidates[0]?.matched_fields.includes('kind'))
    assert.ok((result.candidates[0]?.score ?? 0) > 0.8)

    const noMatch = await service.matchMaterial(
      { filename: 'self.txt', kind: 'text', probe: { filename: 'self.txt', mime: 'text/plain' } },
      defaultSharePolicy(),
    )
    assert.equal(noMatch.status, 'no_match')
    assert.deepEqual(noMatch.candidates, [])

    const textResult = await service.matchText('这里是一个压缩包 zip', defaultSharePolicy())
    assert.equal(textResult.status, 'ok')
    assert.equal(textResult.candidates[0]?.kb_id, 'misc-zip')
    assert.ok(textResult.candidates[0]?.matched_fields.includes('content'))

    const status = service.kbLoadStatus()
    assert.equal(status.state, 'legacy_file')
    assert.equal(status.entries, 2)
    assert.equal(status.external_share_allowed, false)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint local: embedded fallback works and missing custom KB is an error', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-embed-'))
  try {
    const service = new FingerprintService({
      ...localConfig(join(dir, 'data', 'knowledge.jsonl')),
      base_dir: dir,
    })
    const result = await service.matchText('base64 encoding', defaultSharePolicy())
    assert.ok(['ok', 'no_match'].includes(result.status))
    assert.equal(service.kbLoadStatus().state, 'legacy_embedded')
    assert.equal(service.kbLoadStatus().actual_path, '<embedded:data/knowledge.jsonl>')
    assert.equal(service.kbLoadStatus().entries, 16)

    const customMissing = new FingerprintService(localConfig(join(dir, 'missing.jsonl')))
    const missing = await customMissing.matchText('anything', defaultSharePolicy())
    assert.equal(missing.status, 'error')
    assert.ok(missing.error?.includes('无法加载指纹知识库'))
    assert.equal(customMissing.kbLoadStatus().state, 'error')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint KB V2: release package validation, approval, revocation and status', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-release-'))
  try {
    const root = join(dir, 'pack')
    const entries = [
      { id: 'kb-a', summary: 'alpha topic', keywords: ['alpha'] },
      { id: 'kb-b', summary: 'beta topic', keywords: ['beta'] },
    ]
    const { kbPath, manifest } = writeReleasePackage(root, 'r1', entries, {
      revoke: ['kb-b'],
    })
    const config = localConfig(root)
    const service = new FingerprintService(config)
    const result = await service.matchText('alpha beta', defaultSharePolicy())
    assert.equal(result.status, 'ok')
    assert.equal(result.candidates.some(c => c.kb_id === 'kb-b'), false)
    const candidate = result.candidates.find(c => c.kb_id === 'kb-a')
    assert.equal(candidate?.kb_ref?.release_id, 'r1')
    assert.equal(candidate?.kb_ref?.catalog_id, 'cat-test')
    const status = service.kbLoadStatus()
    assert.equal(status.state, 'release')
    assert.equal(status.release_id, 'r1')
    assert.equal(status.catalog_id, 'cat-test')
    assert.equal(status.policy_version, 'p2')
    assert.equal(status.entries, 1)
    assert.equal(status.revoked_count, 1)
    assert.equal(status.kb_sha256, manifest.kb_sha256)

    // Corrupted KB content must fail closed.
    writeFileSync(kbPath, '{}')
    const broken = new FingerprintService(config)
    const failed = await broken.matchText('alpha', defaultSharePolicy())
    assert.equal(failed.status, 'error')
    assert.ok(failed.error?.includes('哈希不一致'))
    assert.equal(broken.kbLoadStatus().state, 'error')

    // Approval scope must include local_reference.
    const root2 = join(dir, 'pack2')
    writeReleasePackage(root2, 'r-pending', entries, { approvedScope: 'pending_review' })
    const pending = new FingerprintService(localConfig(root2))
    const pendingResult = await pending.matchText('alpha', defaultSharePolicy())
    assert.equal(pendingResult.status, 'error')
    assert.ok(pendingResult.error?.includes('未批准') || pendingResult.error?.includes('未获批准'))

    // Tampering manifest hash is detected.
    const root3 = join(dir, 'pack3')
    const pkg3 = writeReleasePackage(root3, 'r3', entries)
    const manifestPath = join(pkg3.releaseDir, 'manifest.json')
    const tampered = JSON.parse(readFileSync(manifestPath, 'utf8')) as Record<string, unknown>
    tampered.entries_count = 999
    writeFileSync(manifestPath, JSON.stringify(tampered))
    const tamperedService = new FingerprintService(localConfig(root3))
    const tamperedResult = await tamperedService.matchText('alpha', defaultSharePolicy())
    assert.equal(tamperedResult.status, 'error')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint KB V2: resolve_reference handles authorization, versions, revocation and excerpts', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-ref-'))
  try {
    const root = join(dir, 'pack')
    const { manifest } = writeReleasePackage(root, 'r1', [
      { id: 'kb-a', summary: 'alpha summary', keywords: ['alpha'] },
    ])
    const baseRef: KbReferenceView = {
      ref_id: 'ref-1',
      catalog_id: 'cat-test',
      kb_id: 'kb-a',
      kb_revision: 1,
      content_sha256: 'a'.repeat(64),
      release_id: 'r1',
      relation: 'context',
      applicability: 'unknown',
      record_type: 'cited',
    }
    const config = localConfig(root)
    const forbidden = resolveReference(config, baseRef, false)
    assert.equal(forbidden.status, 'forbidden')
    assert.equal(forbidden.content, undefined)

    const available = resolveReference(config, baseRef, true)
    assert.equal(available.status, 'available')
    assert.equal(available.content?.title, 'Title kb-a')
    assert.equal(available.release_id, 'r1')

    const legacy = resolveReference(
      config,
      {
        ...baseRef,
        ref_id: 'ref-legacy',
        release_id: 'legacy_unresolved',
        kb_revision: 0,
        legacy_unresolved: true,
        display_excerpt: 'old excerpt',
        display_excerpt_sha256: sha256Hex(Buffer.from('old excerpt', 'utf8')),
      },
      true,
    )
    assert.equal(legacy.status, 'legacy_unresolved')
    assert.equal(legacy.content?.excerpt, 'old excerpt')
    assert.equal(legacy.release_id, undefined)

    const missing = resolveReference(
      config,
      { ...baseRef, ref_id: 'ref-missing', release_id: 'missing-release' },
      true,
    )
    assert.equal(missing.status, 'missing')
    assert.equal(missing.content, undefined)

    const excerptOnly = resolveReference(
      config,
      {
        ...baseRef,
        ref_id: 'ref-excerpt',
        release_id: 'missing-release',
        display_excerpt: 'saved excerpt',
        display_excerpt_sha256: sha256Hex(Buffer.from('saved excerpt', 'utf8')),
      },
      true,
    )
    assert.equal(excerptOnly.status, 'excerpt_only')
    assert.equal(excerptOnly.content?.excerpt, 'saved excerpt')

    // Revocation via current policy.
    writeFileSync(
      join(root, 'policy.json'),
      JSON.stringify({ policy_version: 'p2', revoked_ids: ['kb-a'] }),
    )
    const withdrawn = resolveReference(config, baseRef, true)
    assert.equal(withdrawn.status, 'withdrawn')
    assert.ok(withdrawn.note?.includes('撤回'))
    assert.equal(withdrawn.content?.title, 'Title kb-a')

    // Manifest hash sanity check helper matches.
    const parsedManifest = JSON.parse(
      readFileSync(join(root, 'releases', 'r1', 'manifest.json'), 'utf8'),
    ) as Record<string, unknown>
    void manifest
    void parsedManifest
    assert.ok(manifestCanonicalHash({
      release_id: 'r1',
      catalog_id: 'cat-test',
      kb_file: 'kb.jsonl',
      kb_sha256: 'x',
      entries_count: 1,
      policy_version: 'p1',
      created_at: 't',
      external_share_allowed: false,
      files: [],
    }).length === 64)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint embedding: outbound gate, candidate scoring and sanitized query', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-emb-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, [
      kbEntry('kb-alpha', { summary: 'alpha topic', keywords: ['alpha'] }),
      kbEntry('kb-beta', { summary: 'beta topic', keywords: ['beta'] }),
    ])
    const mock = await startEmbeddingMock(text => {
      if (text.includes('alpha')) return [1, 0]
      if (text.includes('beta')) return [0, 1]
      return [0.7, 0.7]
    })
    try {
      const config = localConfig(kbPath, {
        mode: 'embedding',
        base_url: mock.url,
        model: 'embed-test',
        kb_share_allowed: true,
        min_score: 0.2,
      })
      const service = new FingerprintService(config)
      const result = await service.matchText('please inspect alpha', defaultSharePolicy())
      assert.equal(result.status, 'ok')
      assert.equal(result.backend, 'embedding:embed-test')
      assert.equal(result.external_calls, 1)
      assert.equal(result.candidates[0]?.kb_id, 'kb-alpha')
      assert.equal(result.candidates[0]?.matched_fields[0], 'embedding')
      assert.equal(result.usage?.prompt_tokens, 10)
      const inputs = mock.requests[0]?.input as string[]
      assert.ok(inputs[0]?.includes('please inspect alpha'))
      assert.ok(inputs.some(value => value.includes('alpha topic')))

      // Without explicit KB sharing permission, no HTTP request is made.
      const deniedService = new FingerprintService({ ...config, kb_share_allowed: false })
      const denied = await deniedService.matchText('alpha', defaultSharePolicy())
      assert.equal(denied.status, 'unconfigured')
      assert.ok(denied.error?.includes('外发未授权'))
      const requestCount = mock.requests.length
      assert.equal(requestCount, 1)

      // Material content is sanitized and only included when share_allowed=true.
      const policy = makeSharePolicy(['PRIVATE_MARKER'])
      await service.matchMaterial(
        {
          filename: 'notes.txt',
          material_id: 'm1',
          kind: 'text',
          local_text: 'PRIVATE_MARKER flag{secret_candidate} alpha',
          share_allowed: true,
        },
        policy,
      )
      const lastBody = JSON.stringify(mock.requests.at(-1))
      assert.equal(lastBody.includes('PRIVATE_MARKER'), false)
      assert.equal(lastBody.includes('flag{secret_candidate}'), false)
      assert.ok(lastBody.includes('[REDACTED_PRIVATE]'))
      const bodyNoShare = await service.matchMaterial(
        {
          filename: 'notes.txt',
          material_id: 'm2',
          kind: 'text',
          local_text: 'should not leave alpha',
          share_allowed: false,
        },
        defaultSharePolicy(),
      )
      assert.ok(bodyNoShare.status === 'ok' || bodyNoShare.status === 'no_match')
      const lastQuery = (mock.requests.at(-1)?.input as string[])[0] ?? ''
      assert.equal(lastQuery.includes('should not leave'), false)
    } finally {
      await mock.close()
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint local_model: index-based matching and metadata validation', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-lm-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, [
      kbEntry('kb-a', { summary: 'alpha', keywords: ['alpha'] }),
      kbEntry('kb-b', { summary: 'beta', keywords: ['beta'] }),
    ])
    const indexBase = join(dir, 'index')
    const indexPath = `${indexBase}.jsonl`
    writeFileSync(
      indexPath,
      [
        JSON.stringify({ kb_id: 'kb-a', model: 'local-m', vector: [1, 0] }),
        JSON.stringify({ kb_id: 'kb-b', model: 'local-m', vector: [0, 1] }),
      ].join('\n') + '\n',
    )
    writeFileSync(
      `${indexBase}.meta.json`,
      JSON.stringify({
        count: 2,
        kb_sha256: sha256Hex(readFileSync(kbPath)),
        doc_text_version: 'kbtext-v1',
        max_length: 320,
      }),
    )
    const mock = await startEmbeddingMock(_text => [1, 0])
    try {
      const config = localConfig(kbPath, {
        mode: 'local_model',
        base_url: mock.url,
        model: 'local-m',
        index_path: indexPath,
        min_score: 0.2,
      })
      const service = new FingerprintService(config)
      assert.equal(service.kbLoadStatus().state, 'not_loaded')
      const status = service.localStatus()
      assert.equal(status.ok, true)
      assert.equal(status.status.state, 'legacy_file')
      const result = await service.matchText('query', defaultSharePolicy())
      assert.equal(result.status, 'ok')
      assert.equal(result.backend, 'local-model:local-m')
      assert.equal(result.candidates[0]?.kb_id, 'kb-a')
      assert.equal(result.candidates[0]?.matched_fields[0], 'local-model')
      assert.equal(mock.requests.length, 1)

      // Meta count mismatch fails closed before any request.
      writeFileSync(`${indexBase}.meta.json`, JSON.stringify({ count: 3 }))
      const broken = new FingerprintService(config)
      const failed = await broken.matchText('query', defaultSharePolicy())
      assert.equal(failed.status, 'error')
      assert.ok(failed.error?.includes('条目数量'))

      // A different document-text representation must fail closed as well.
      writeFileSync(`${indexBase}.meta.json`, JSON.stringify({ doc_text_version: 'kbtext-v0' }))
      const stale = new FingerprintService(config)
      const staleResult = await stale.matchText('query', defaultSharePolicy())
      assert.equal(staleResult.status, 'error')
      assert.ok(staleResult.error?.includes('文本表示版本'))
    } finally {
      await mock.close()
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('fingerprint fusion: hybrid RRF merges semantic and keyword channels', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-fusion-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeJsonl(kbPath, [
      kbEntry('kb-alpha', { summary: 'alpha keyword entry', keywords: ['alpha', 'topic'] }),
      kbEntry('kb-beta', { summary: 'semantic entry', keywords: ['beta'] }),
    ])
    const mock = await startEmbeddingMock(text => {
      if (text.includes('alpha')) return [1, 0]
      if (text.includes('semantic entry')) return [1, 0]
      return [0, 1]
    })
    try {
      const config = localConfig(kbPath, {
        mode: 'embedding',
        base_url: mock.url,
        model: 'embed-test',
        kb_share_allowed: true,
        min_score: 0.1,
        fusion: true,
      })
      const service = new FingerprintService(config)
      const result = await service.matchText('alpha topic', defaultSharePolicy())
      assert.equal(result.status, 'ok')
      assert.equal(result.backend.startsWith('hybrid:embedding:embed-test'), true)
      assert.ok(result.candidates.some(c => c.kb_id === 'kb-alpha'))
      const fused = result.candidates.find(c => c.kb_id === 'kb-alpha')
      assert.ok(fused?.matched_fields.includes('hybrid:both'))
    } finally {
      await mock.close()
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
    const fused = fuseCandidates(
      [
        { kb_id: 'b', title: 'b', score: 0.9, source: 's', excerpt: 'e', matched_fields: ['embedding'] },
        { kb_id: 'a', title: 'a', score: 0.8, source: 's', excerpt: 'e', matched_fields: ['embedding'] },
      ],
      [
        { kb_id: 'c', title: 'c', score: 0.6, source: 's', excerpt: 'e', matched_fields: ['content'] },
        { kb_id: 'a', title: 'a', score: 0.5, source: 's', excerpt: 'e', matched_fields: ['filename'] },
      ],
      3,
    )
    assert.deepEqual(fused.map(c => c.kb_id), ['a', 'b', 'c'])
    assert.ok(fused[0]?.matched_fields.includes('hybrid:both'))
    assert.ok((fused[0]?.score ?? 0) > 0.95)
    assert.ok(fused[1] && fused[1].score > 0.4 && fused[1].score < 1)
  }
})

test('fingerprint query: text merges with structured material fields and probe extras', async () => {
  const { buildQueryText } = await import('../src/fingerprint/embedding.ts')
  const policy = makeSharePolicy([])
  const merged = buildQueryText(
    {
      filename: 'vmshare_abc.zip',
      kind: 'archive',
      probe: {
        extension: 'zip',
        archive: { format: 'zip', entry_count: 2, entries: [{ name: 'encryptor' }, { name: 'cipher.bin' }] },
        // Model-style untyped observations under custom keys.
        binary_strings: ['SIMD_TINY_BLOCK_IS_A_NIGHTMARE!!'],
        contents: ['encryptor', 'cipher.bin'],
      },
      text: 'CTF crypto challenge: ELF encryptor + 32-byte cipher.bin',
    },
    policy,
  )
  // Structured half survived alongside the clue.
  assert.ok(merged.includes('archive: format=zip'))
  assert.ok(merged.includes('entries=[encryptor, cipher.bin]'))
  assert.ok(merged.includes('clue: CTF crypto challenge'))
  // Custom probe string arrays are folded into the query.
  assert.ok(merged.includes('SIMD_TINY_BLOCK_IS_A_NIGHTMARE!!'))
  assert.ok(merged.includes('observed:'))
})

test('fingerprint query: structured-only and text-only inputs stay unchanged', async () => {
  const { buildQueryText } = await import('../src/fingerprint/embedding.ts')
  const policy = makeSharePolicy([])
  const materialOnly = buildQueryText({ filename: 'chall.elf', kind: 'elf', probe: { elf: { machine: 'x86-64' } } }, policy)
  assert.ok(!materialOnly.includes('clue:'))
  assert.ok(!materialOnly.includes('observed:'))
  const textOnly = buildQueryText({ filename: 'text', kind: 'text', text: 'zip known plaintext attack' }, policy)
  assert.ok(textOnly.includes('clue: zip known plaintext attack'))
})

test('fingerprint tool: text + filename does not drop the structured half', async () => {
  const { apply } = await import('../src/index.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-fp-merge-'))
  try {
    const kbPath = join(dir, 'kb.jsonl')
    writeFileSync(kbPath, [
      JSON.stringify(kbEntry('zip-plain', { summary: 'ZIP known plaintext attack', keywords: ['zip', 'known plaintext'], excerpt: 'ZIP 明文攻击' })),
      JSON.stringify(kbEntry('elf-rev', { summary: 'ELF reverse engineering', keywords: ['elf', 'reverse'], excerpt: 'ELF 逆向' })),
    ].join('\n') + '\n')
    writeFileSync(join(dir, 'config.toml'), `
[fingerprint]
mode = "local"
kb_path = "${kbPath}"
min_score = 0.1
max_candidates = 5
`)
    const registered: Array<Record<string, unknown>> = []
    apply({ tools: { register: (t: Record<string, unknown>) => registered.push(t) }, get: () => undefined } as never, { configDir: dir })
    const tool = registered.find(t => t.name === 'baton_fingerprint_match')!
    const run = tool.execute as (a: unknown) => Promise<Record<string, unknown>>

    // text-only (no material fields) -> free-text path
    const textOnly = await run({ text: 'known plaintext zip' })
    assert.equal(textOnly.status, 'ok')
    assert.ok((textOnly.candidates as Array<{ kb_id: string }>).some(c => c.kb_id === 'zip-plain'))

    // text + filename -> material path that still sees the keyword from the text
    const merged = await run({ filename: 'challenge.zip', kind: 'archive', text: 'zip known plaintext attack' })
    assert.equal(merged.status, 'ok')
    assert.ok((merged.candidates as Array<{ kb_id: string }>).some(c => c.kb_id === 'zip-plain'))
    // and material keyword from filename still matches too
    const material = await run({ filename: 'elf_reverse.bin', kind: 'elf' })
    assert.ok((material.candidates as Array<{ kb_id: string }>).some(c => c.kb_id === 'elf-rev'))

    const empty = await run({})
    assert.equal(empty.status, 'error')
    assert.match(String(empty.error), /需要提供 text 或 filename/)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
