import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  MAX_EXCERPT_CHARS,
  CandidateStore,
  detectCandidatesInText,
  normalizeCandidateValue,
  readBoundedLog,
  sanitizeExcerpt,
} from '../src/observer.ts'

test('observer detect: required forms, placeholders, CJK and line numbers', () => {
  const text = [
    'example candidate: flag{demo_candidate}',
    'CTF{placeholder}',
    'DASCTF{test_flag_123}',
    'FLAG{placeholder}',
    '中文上下文：发现 flag{中文候选} 需要人工判断，以及 CTF{another_one}。',
    'no match here: flag{} and just words',
  ].join('\n')
  const found = detectCandidatesInText(text)
  assert.deepEqual(found.map(c => c.value), [
    'flag{demo_candidate}',
    'CTF{placeholder}',
    'DASCTF{test_flag_123}',
    'FLAG{placeholder}',
    'flag{中文候选}',
    'CTF{another_one}',
  ])
  assert.deepEqual(found.map(c => c.line), [1, 2, 3, 4, 5, 5])
  for (const c of found) {
    assert.ok(c.excerpt.includes(c.value), `excerpt must contain ${c.value}: ${c.excerpt}`)
    assert.ok(Array.from(c.excerpt).length <= MAX_EXCERPT_CHARS)
    assert.equal(c.excerpt.includes('\n'), false)
  }
  assert.equal(found[0]?.excerpt, 'example candidate: flag{demo_candidate}')
})

test('observer detect: skips C++ brace-init and code constructs', () => {
  const text = [
    'uintptr_t{0} int64_t{0x10} size_t{12}',
    'try{ return 1 } struct{ int x; } if{ true }',
    'map[string]interface{}{"k":"v"}',
    'real flag{kept_here}',
  ].join('\n')
  const found = detectCandidatesInText(text)
  // `normalize_table`-like identifiers are not produced by the regex; `map[...]` is
  // skipped as a code construct, while the real flag is kept.
  assert.deepEqual(found.map(c => c.value), ['flag{kept_here}'])
})

test('observer detect: keeps apostrophes and 0CTF prefixes, skips placeholders and code noise', () => {
  const text = [
    "DASCTF{it's_a_demo_flag!}",
    "CTF2{another'one}",
    '0CTF{zero_leading_prefix}',
    'NSSCTF{normal_flag}',
    'secret:DASCTF{key:value}',
    'AbstractAdapter{ }',
    'flag{...}',
    '\\section{intro} \\mathbf{x} \\limits_{n}',
    'DASCTF{[A-Za-z0-9_]+}',
    'div{color:red} .btn{color:red} a:hover{color:red}',
    'finally{cleanup}',
    'try{ return 1 } struct{ int x; }',
  ].join('\n')
  assert.deepEqual(detectCandidatesInText(text).map(c => c.value), [
    "DASCTF{it's_a_demo_flag!}",
    "CTF2{another'one}",
    '0CTF{zero_leading_prefix}',
    'NSSCTF{normal_flag}',
    'DASCTF{key:value}',
  ])
})

test('observer detect: long line excerpt windows around match and stays bounded', () => {
  const prefix = 'p'.repeat(500)
  const suffix = 's'.repeat(500)
  const found = detectCandidatesInText(`${prefix} flag{middle_match} ${suffix}`)
  assert.equal(found.length, 1)
  const excerpt = found[0]?.excerpt ?? ''
  assert.ok(excerpt.includes('flag{middle_match}'))
  assert.ok(Array.from(excerpt).length <= MAX_EXCERPT_CHARS)
  assert.ok(excerpt.startsWith('…'))
  assert.ok(excerpt.endsWith('…'))
  const whole = 'short line flag{abc} end'
  assert.equal(detectCandidatesInText(whole)[0]?.excerpt, whole)
})

test('observer detect: sanitizeExcerpt flattens controls and truncates', () => {
  const out = sanitizeExcerpt('a\nb\tc  d\r\ne')
  assert.equal(out, 'a b c d e')
  const long = sanitizeExcerpt('x'.repeat(400))
  assert.equal(Array.from(long).length, MAX_EXCERPT_CHARS)
  assert.ok(long.endsWith('…'))
})

test('observer normalize: trims quotes/punctuation and collapses whitespace', () => {
  assert.equal(normalizeCandidateValue('  `flag{x}`. '), 'flag{x}')
  assert.equal(normalizeCandidateValue('flag{a}!'), 'flag{a}')
  assert.equal(normalizeCandidateValue('x\ty   z'), 'x y z')
  assert.equal(normalizeCandidateValue('   '), '')
})

test('observer store: ingest creates candidate and merges sources across calls', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-'))
  try {
    const file = join(dir, 'observe', 'candidates.json')
    const store = new CandidateStore(file)
    const first = store.ingestToolResult({
      toolName: 'bash',
      callId: 'c1',
      sessionId: 's1',
      text: 'output has flag{test_one} here',
    })
    assert.equal(first.length, 1)
    assert.equal(first[0]?.created, true)
    const id = first[0]!.candidate_id

    const replay = store.ingestToolResult({
      toolName: 'bash',
      callId: 'c1',
      sessionId: 's1',
      text: 'output has flag{test_one} here',
    })
    assert.equal(replay[0]?.skipped_replay, true)
    assert.equal(replay[0]?.created, false)

    const second = store.ingestToolResult({
      toolName: 'read',
      callId: 'c2',
      sessionId: 's2',
      text: 'file contains flag{test_one} again',
    })
    assert.equal(second[0]?.candidate_id, id)
    assert.equal(second[0]?.merged_source, true)
    assert.equal(store.list()[0]?.sources.length, 2)
    assert.deepEqual(store.counts(), { total: 1, pending: 1, confirmed: 0, excluded: 0 })

    // A different file-derived value is kept distinct.
    const distinct = store.ingestToolResult({
      toolName: 'read',
      callId: 'c3',
      sessionId: 's2',
      text: 'other CTF{another_value}',
    })
    assert.equal(distinct[0]?.created, true)
    assert.equal(store.counts().total, 2)

    // Reload from disk preserves candidates and replay ids.
    const reloaded = new CandidateStore(file)
    assert.equal(reloaded.counts().total, 2)
    assert.equal(
      reloaded.ingestToolResult({
        toolName: 'bash',
        callId: 'c1',
        sessionId: 's1',
        text: 'output has flag{test_one} here',
      })[0]?.skipped_replay,
      true,
    )
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer store: human decisions, idempotency and clear', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-'))
  try {
    const store = new CandidateStore(join(dir, 'candidates.json'))
    const result = store.ingestToolResult({
      toolName: 'mcp__ida__get_bytes',
      callId: 'call-1',
      text: 'bytes: flag{decided} tail',
    })
    const id = result[0]!.candidate_id
    const confirmed = store.decide(id, 'confirmed', 'looks like the real flag')
    assert.equal(confirmed?.status, 'confirmed')
    assert.ok(confirmed?.decided_at)
    assert.equal(confirmed?.decision_note, 'looks like the real flag')
    assert.deepEqual(store.counts(), { total: 1, pending: 0, confirmed: 1, excluded: 0 })

    // Re-discussing the same value merges the source but never flips back to pending.
    const again = store.ingestToolResult({ toolName: 'bash', callId: 'call-2', text: 'flag{decided}' })
    assert.equal(again[0]?.merged_source, true)
    assert.equal(store.list()[0]?.status, 'confirmed')

    const excluded = store.decide(id, 'excluded', 'decoy')
    assert.equal(excluded?.status, 'excluded')
    assert.equal(excluded?.decision_note, 'decoy')

    const pending = store.decide(id, 'pending')
    assert.equal(pending?.status, 'pending')
    assert.equal(pending?.decided_at, undefined)
    assert.equal(pending?.decision_note, undefined)

    store.decide(id, 'excluded')
    assert.equal(store.clear('excluded'), 1)
    assert.equal(store.counts().total, 0)
    assert.equal(store.decide('missing-id', 'confirmed'), undefined)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer store: bounded log read rejects traversal and symlinks', async () => {
  const { mkdirSync, writeFileSync, symlinkSync } = await import('node:fs')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-log-'))
  try {
    mkdirSync(join(dir, 'problems/p1/attempts/a1'), { recursive: true })
    writeFileSync(join(dir, 'problems/p1/attempts/a1/attempt.log'), 'ok flag{from_log}\n')
    writeFileSync(join(dir, 'outside.txt'), 'flag{outside}\n')
    symlinkSync(join(dir, 'outside.txt'), join(dir, 'problems/p1/attempts/a1/link.log'))
    assert.equal(readBoundedLog(dir, 'problems/p1/attempts/a1/attempt.log'), 'ok flag{from_log}\n')
    assert.equal(readBoundedLog(dir, '../outside.txt'), undefined)
    assert.equal(readBoundedLog(dir, '/etc/passwd'), undefined)
    assert.equal(readBoundedLog(dir, 'problems/p1/attempts/a1/link.log'), undefined)
    assert.equal(readBoundedLog(dir, 'problems/p1/attempts/a1/missing.log'), undefined)

    const store = new CandidateStore(join(dir, 'candidates.json'))
    const ing = store.ingestLogFile({
      dataDir: dir,
      relPath: 'problems/p1/attempts/a1/attempt.log',
      toolName: 'bash',
      callId: 'log-call-1',
    })
    assert.equal(ing.length, 1)
    assert.equal(store.list()[0]?.sources[0]?.kind, 'log')
    assert.equal(store.list()[0]?.sources[0]?.line, 1)
    assert.equal(store.list()[0]?.value, 'flag{from_log}')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer integration: ctx.on tools/result and pre-execute feed candidates', async () => {
  const { apply } = await import('../src/index.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-hook-'))
  try {
    const registered: Array<Record<string, unknown>> = []
    const listeners: Record<string, Array<(...args: unknown[]) => unknown>> = {}
    const ctx = {
      tools: { register(tool: Record<string, unknown>) { registered.push(tool); return () => {} } },
      on(event: string, listener: (...args: unknown[]) => unknown) {
        (listeners[event] ??= []).push(listener)
        return () => {}
      },
      get() { return undefined },
      inject() { return undefined },
    }
    apply(ctx as never, { configDir: dir })
    assert.ok((listeners['tools/result'] ?? []).length === 1, 'tools/result listener registered')
    assert.ok((listeners['tools/pre-execute'] ?? []).length === 1, 'tools/pre-execute listener registered')

    const resultListener = listeners['tools/result']![0]!
    resultListener(
      { name: 'mcp__ida_pro_mcp__get_bytes', callId: 'call-9', agent: { id: 'session-abc' } },
      { isError: false, content: [{ type: 'text', text: 'hexdump ... flag{mcp_found} ...' }] },
    )
    const { CandidateStore } = await import('../src/observer.ts')
    // Per-session bucketing: this result carried agent.id = 'session-abc'.
    const store = new CandidateStore(join(dir, 'observer', 'sessions', 'session-abc', 'candidates.json'))
    assert.equal(store.counts().total, 1)
    assert.equal(store.list()[0]?.value, 'flag{mcp_found}')
    assert.equal(store.list()[0]?.sources[0]?.tool_name, 'mcp__ida_pro_mcp__get_bytes')
    assert.equal(store.list()[0]?.sources[0]?.session_id, 'session-abc')

    // pre-execute input scan + next() pass-through
    let nextCalled = false
    const preListener = listeners['tools/pre-execute']![0]!
    const decision = await (preListener(
      { name: 'bash', callId: 'call-10', agent: { id: 'session-abc' }, arguments: { command: 'echo CTF{input_found}' } },
      () => { nextCalled = true; return Promise.resolve({ kind: 'allow' }) },
    ) as Promise<{ kind: string }>)
    assert.equal(nextCalled, true)
    assert.deepEqual(decision, { kind: 'allow' })
    const after = new CandidateStore(join(dir, 'observer', 'sessions', 'session-abc', 'candidates.json'))
    assert.equal(after.counts().total, 2)
    assert.ok(after.list().some(c => c.value === 'CTF{input_found}'))
    assert.equal(after.list().find(c => c.value === 'CTF{input_found}')?.sources[0]?.kind, 'input')

    // Template/code fragments in input commands must not become candidates;
    // submit-flag arguments are an echo of a candidate, not new evidence.
    await (preListener(
      { name: 'bash', callId: 'call-10b', agent: { id: 'session-abc' }, arguments: { command: 'echo inv{i} tarprobe{i} sample_flag{abc_123}' } },
      () => Promise.resolve({ kind: 'allow' }),
    ) as Promise<{ kind: string }>)
    await (preListener(
      { name: 'ctf2_submit_flag', callId: 'call-10c', agent: { id: 'session-abc' }, arguments: { flag: 'CTF{submitted_echo}' } },
      () => Promise.resolve({ kind: 'allow' }),
    ) as Promise<{ kind: string }>)
    const afterNoise = new CandidateStore(join(dir, 'observer', 'sessions', 'session-abc', 'candidates.json'))
    assert.equal(afterNoise.counts().total, 2)
    assert.equal(afterNoise.list().some(c => c.value === 'CTF{submitted_echo}'), false)

    // Error results are ignored.
    resultListener(
      { name: 'bash', callId: 'call-11' },
      { isError: true, content: [{ type: 'text', text: 'flag{should_ignore}' }] },
    )
    const afterError = new CandidateStore(join(dir, 'observer', 'sessions', 'session-abc', 'candidates.json'))
    assert.equal(afterError.counts().total, 2)

    // baton_search snippets are external reference text; they must not create
    // candidates (Flysystem `AbstractAdapter{}` / code fragments were noise).
    resultListener(
      { name: 'baton_search', callId: 'call-search', agent: { id: 'session-abc' } },
      { isError: false, content: [{ type: 'text', text: '{"results":[{"summary":"AbstractAdapter{ } and flag{search_noise}"}]}' }] },
    )
    const afterSearch = new CandidateStore(join(dir, 'observer', 'sessions', 'session-abc', 'candidates.json'))
    assert.equal(afterSearch.counts().total, 2)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer integration: escaped newlines in JSON values do not create nflag duplicates', async () => {
  const { apply } = await import('../src/index.ts')
  const { CandidateStore, detectCandidatesInText } = await import('../src/observer.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-escape-'))
  try {
    const listeners: Record<string, Array<(...args: unknown[]) => unknown>> = {}
    const ctx = {
      tools: { register() { return () => {} } },
      on(event: string, listener: (...args: unknown[]) => unknown) {
        (listeners[event] ??= []).push(listener)
        return () => {}
      },
      get() { return undefined },
      inject() { return undefined },
    }
    apply(ctx as never, { configDir: dir })
    const resultListener = listeners['tools/result']![0]!
    // A tool result whose value contains a real newline before a flag; naive
    // JSON.stringify would produce "\\nflag{...}" and match "nflag{...}".
    resultListener(
      { name: 'bash', callId: 'call-nl' },
      { isError: false, content: [], value: 'hello\nflag{nl_real}\n' },
    )
    // No agent on this call: candidates land in the shared `_global` bucket.
    const store = new CandidateStore(join(dir, 'observer', 'sessions', '_global', 'candidates.json'))
    assert.deepEqual(store.list().map(c => c.value), ['flag{nl_real}'])
    // Raw JSON text still yields the real value, never an `nflag{...}` alias.
    const fromJson = detectCandidatesInText(JSON.stringify('hello\nflag{x}')).map(c => c.value)
    assert.deepEqual(fromJson, ['flag{x}'])
    assert.equal(fromJson.includes('nflag{x}'), false)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer hub: per-session buckets keep candidates isolated and aggregate on read', async () => {
  const { ObserverHub, bucketNameForSession } = await import('../src/observer.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-hub-'))
  try {
    const hub = new ObserverHub(join(dir, 'observer'))
    hub.store('session-a').ingestToolResult({ toolName: 'bash', callId: 'c1', sessionId: 'session-a', text: 'flag{session_a}' })
    hub.store('session-b').ingestToolResult({ toolName: 'bash', callId: 'c2', sessionId: 'session-b', text: 'flag{session_b}' })
    hub.store(undefined).ingestToolResult({ toolName: 'manual', callId: 'c3', text: 'flag{global}' })

    const a = hub.view('session-a')
    assert.deepEqual(a.candidates.map(c => c.value), ['flag{session_a}'])
    assert.equal(a.counts.total, 1)
    const b = hub.view('session-b')
    assert.deepEqual(b.candidates.map(c => c.value), ['flag{session_b}'])

    // Reading without a session aggregates across every bucket.
    const all = hub.view()
    assert.equal(all.counts.total, 3)
    assert.deepEqual(all.buckets.map(bucket => bucket.session_id).sort(), ['_global', 'session-a', 'session-b'])

    // Persistence: a fresh hub over the same root sees the same buckets.
    const reopened = new ObserverHub(join(dir, 'observer'))
    assert.deepEqual(reopened.view('session-a').candidates.map(c => c.value), ['flag{session_a}'])

    // Candidate ids are globally unique so a decision can find its bucket.
    const id = reopened.view('session-b').candidates[0]!.id
    const owner = reopened.locate(id)
    assert.ok(owner)
    assert.equal(owner!.decide(id, 'confirmed')?.status, 'confirmed')
    assert.equal(reopened.view('session-b').counts.confirmed, 1)
    assert.equal(reopened.view('session-a').counts.confirmed, 0)

    // Unsafe session keys never escape the sessions directory.
    assert.notEqual(bucketNameForSession('../../etc'), '../../etc')
    assert.ok(!bucketNameForSession('../x').includes('/'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer hub: summary keeps per-session pending candidates without merging buckets', async () => {
  const { ObserverHub } = await import('../src/observer.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-summary-'))
  try {
    const hub = new ObserverHub(join(dir, 'observer'))
    hub.store('session-a').ingestToolResult({ toolName: 'bash', callId: 'c1', sessionId: 'session-a', text: 'flag{session_a}' })
    hub.store('session-a').ingestToolResult({ toolName: 'bash', callId: 'c2', sessionId: 'session-a', text: 'flag{session_a}\nflag{a_second}' })
    hub.store('session-b').ingestToolResult({ toolName: 'bash', callId: 'c3', sessionId: 'session-b', text: 'flag{session_b}' })
    hub.store('session-b').ingestToolResult({ toolName: 'bash', callId: 'c4', sessionId: 'session-b', text: 'flag{decided}' })
    // Confirm one candidate in session-b; it must not appear as pending.
    const confirmedId = hub.view('session-b').candidates.find(c => c.value === 'flag{decided}')!.id
    hub.decide(confirmedId, 'confirmed', undefined, 'session-b')

    const summary = hub.summary(2)
    assert.equal(summary.counts.total, 4)
    assert.equal(summary.counts.pending, 3)
    assert.equal(summary.counts.confirmed, 1)
    const a = summary.sessions.find(s => s.session_id === 'session-a')!
    const b = summary.sessions.find(s => s.session_id === 'session-b')!
    assert.deepEqual(a.pending_candidates.map(c => c.value).sort(), ['flag{a_second}', 'flag{session_a}'])
    assert.deepEqual(b.pending_candidates.map(c => c.value), ['flag{session_b}'])
    assert.deepEqual(a.pending_candidates.map(c => c.value).includes('flag{session_b}'), false)
    assert.equal(a.pending_candidates.every(c => c.source_count >= 1), true)
    assert.ok(a.latest_at)
    // Limit is honoured for sessions with many pending values.
    assert.equal(hub.summary(1).sessions.find(s => s.session_id === 'session-a')!.pending_candidates.length, 1)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer hub: clearAll clears every bucket, single clear only touches one', async () => {
  const { ObserverHub } = await import('../src/observer.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-clear-'))
  try {
    const hub = new ObserverHub(join(dir, 'observer'))
    hub.store('session-a').ingestToolResult({ toolName: 'bash', callId: 'a1', sessionId: 'session-a', text: 'flag{clear_a}' })
    hub.store('session-b').ingestToolResult({ toolName: 'bash', callId: 'b1', sessionId: 'session-b', text: 'flag{clear_b}' })
    hub.store(undefined).ingestToolResult({ toolName: 'bash', callId: 'g1', text: 'flag{clear_g}' })

    const removedOne = hub.store('session-a').clear()
    assert.equal(removedOne, 1)
    assert.equal(hub.view('session-a').counts.total, 0)
    assert.equal(hub.view('session-b').counts.total, 1)

    const removedAll = hub.clearAll()
    assert.equal(removedAll, 2) // session-b + global
    assert.equal(hub.view().counts.total, 0)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer hub: same value across sessions merges in aggregate and decision propagates', async () => {
  const { ObserverHub } = await import('../src/observer.ts')
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-merge-'))
  try {
    const hub = new ObserverHub(join(dir, 'observer'))
    const value = 'DASCTF{same_value_two_sessions}'
    hub.store('session-a').ingestToolResult({ toolName: 'bash', callId: 'a1', sessionId: 'session-a', text: `found ${value}` })
    hub.store('session-b').ingestToolResult({ toolName: 'bash', callId: 'b1', sessionId: 'session-b', text: `again ${value}` })

    const all = hub.view()
    assert.equal(all.counts.total, 1, 'aggregate counts unique values, not per-bucket rows')
    assert.equal(all.candidates.length, 1)
    assert.equal(all.candidates[0]?.sources.length, 2)
    assert.deepEqual(all.candidates[0]?.session_ids?.sort(), ['session-a', 'session-b'])
    assert.equal(hub.view('session-a').candidates.length, 1)
    assert.equal(hub.view('session-b').candidates.length, 1)

    const id = all.candidates[0]!.id
    // Decision from the aggregate view applies to every bucket holding the id.
    assert.equal(hub.decide(id, 'confirmed', 'aggregate confirm')?.status, 'confirmed')
    assert.equal(hub.view('session-a').candidates[0]?.status, 'confirmed')
    assert.equal(hub.view('session-b').candidates[0]?.status, 'confirmed')
    assert.equal(hub.view().counts.confirmed, 1)

    // A pinned/current-session decision only changes that bucket.
    assert.equal(hub.decide(id, 'excluded', 'single session reject', 'session-a')?.status, 'excluded')
    assert.equal(hub.view('session-a').candidates[0]?.status, 'excluded')
    assert.equal(hub.view('session-b').candidates[0]?.status, 'confirmed')
    // Aggregate precedence: confirmed wins over excluded.
    assert.equal(hub.view().candidates[0]?.status, 'confirmed')

    // Excluding from the aggregate view propagates to both buckets.
    assert.equal(hub.decide(id, 'excluded', 'reject everywhere')?.status, 'excluded')
    assert.equal(hub.view('session-b').candidates[0]?.status, 'excluded')
    assert.equal(hub.view().candidates[0]?.status, 'excluded')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('observer detect: filters template/code fragments from input and tool output', () => {
  const input = detectCandidatesInText(
    [
      'for i in range(8): print(f"inv{i}")',
      'inv{i+1} out{i+1} x1_{i+1} e_{i+1}',
      'entry_{i:04d} tarprobe{i} sample_flag{abc_123} decode_{name}',
      'splice_from_pipe_{begin,end,next}',
      'real input CTF{input_found} d3ctf{real_input_flag}',
    ].join('\n'),
    { source: 'input' },
  )
  assert.deepEqual(input.map(c => c.value), ['CTF{input_found}', 'd3ctf{real_input_flag}'])

  const tool = detectCandidatesInText(
    [
      'entry_{i:04d} splice_from_pipe_{begin,end,next} inv{i+1}',
      'DASCTF{key:value} CTF{placeholder} d3ctf{tool_result_flag}',
      'hxp{short_lower_prefix}',
    ].join('\n'),
    { source: 'tool' },
  )
  assert.deepEqual(tool.map(c => c.value), [
    'DASCTF{key:value}',
    'CTF{placeholder}',
    'd3ctf{tool_result_flag}',
    'hxp{short_lower_prefix}',
  ])
})

test('observer store: input-source template noise is dropped, real input candidate kept', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-observer-input-'))
  try {
    const store = new CandidateStore(join(dir, 'candidates.json'))
    const result = store.ingestToolResult({
      toolName: 'bash',
      callId: 'call-input',
      text: 'inv{i} parse_slab(); sample_flag{abc_123} CTF{input_found}',
      kind: 'input',
    })
    assert.equal(result.length, 1)
    assert.deepEqual(store.list().map(c => c.value), ['CTF{input_found}'])
    assert.equal(store.counts().total, 1)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
