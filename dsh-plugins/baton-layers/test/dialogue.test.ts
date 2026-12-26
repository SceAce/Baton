import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { DialogueService, normalizeDialogueBaseUrl } from '../src/dialogue.ts'
import {
  normalizeChatUrl,
  routerFromDialogueConfig,
} from '../src/llm.ts'
import { defaultSharePolicy, makeSharePolicy } from '../src/privacy.ts'

interface Capture {
  path: string
  body: Record<string, unknown>
}

async function startMock(
  handler: (request: Capture, index: number) => { status?: number; body: unknown },
): Promise<{ url: string; root: string; requests: Capture[]; close: () => Promise<void> }> {
  const requests: Capture[] = []
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    let raw = ''
    req.on('data', chunk => {
      raw += chunk
    })
    req.on('end', () => {
      const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {}
      const capture = { path: req.url ?? '', body }
      requests.push(capture)
      const reply = handler(capture, requests.length - 1)
      res.statusCode = reply.status ?? 200
      res.setHeader('content-type', 'application/json')
      res.end(JSON.stringify(reply.body))
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (!address || typeof address === 'string') throw new Error('no address')
  const root = `http://127.0.0.1:${address.port}`
  return {
    url: `${root}/v1`,
    root,
    requests,
    close: () => new Promise<void>(resolve => server.close(() => resolve())),
  }
}

function chatResponse(content: string): unknown {
  return {
    choices: [{ message: { content }, finish_reason: 'stop' }],
    usage: { prompt_tokens: 12, completion_tokens: 8 },
  }
}

test('dialogue: two-phase organizer then reasoning with sanitized outbound content', async () => {
  const mock = await startMock((_req, index) => ({
    body:
      index === 0
        ? chatResponse('背景摘要')
        : chatResponse(
            JSON.stringify({
              summary: '整体判断',
              suggestions: [
                {
                  text: '尝试检查隐藏字符',
                  rationale: '因为资料提到 Base64',
                  evidence_refs: ['notes.txt'],
                },
              ],
            }),
          ),
  }))
  try {
    const service = new DialogueService({
      base_url: mock.url,
      small_model: 'small-model',
      reasoning_model: 'reason-model',
      timeout_secs: 10,
    })
    assert.equal(service.isConfigured(), true)
    const outcome = await service.consult({
      question: '下一步做什么？ PRIVATE_MARK',
      context: '附件里有 flag{demo_candidate} 和 token=supersecret',
      share: makeSharePolicy(['PRIVATE_MARK']),
    })
    assert.equal(outcome.status, 'ok')
    assert.equal(outcome.error, undefined)
    assert.equal(outcome.summary, '整体判断')
    assert.equal(outcome.suggestions.length, 1)
    assert.equal(outcome.suggestions[0]?.text, '尝试检查隐藏字符')
    assert.deepEqual(outcome.suggestions[0]?.evidence_refs, ['notes.txt'])
    assert.equal(outcome.steps.length, 2)
    assert.equal(outcome.steps[0]?.name, 'organizer')
    assert.equal(outcome.steps[0]?.status, 'ok')
    assert.equal(outcome.steps[0]?.model, 'small-model')
    assert.equal(outcome.steps[1]?.name, 'reasoning')
    assert.equal(outcome.steps[1]?.status, 'ok')
    assert.equal(outcome.steps[1]?.model, 'reason-model')
    assert.equal(mock.requests.length, 2)
    const sent = JSON.stringify(mock.requests)
    assert.equal(sent.includes('PRIVATE_MARK'), false)
    assert.equal(sent.includes('flag{demo_candidate}'), false)
    assert.equal(sent.includes('supersecret'), false)
    assert.ok(sent.includes('[REDACTED_PRIVATE]'))
    assert.ok(sent.includes('[REDACTED_CANDIDATE]'))
    assert.equal(mock.requests[0]?.path, '/v1/chat/completions')
    const messages0 = mock.requests[0]?.body.messages as Array<Record<string, string>>
    assert.ok(messages0[0]?.content.includes('背景整理小模型'))
    const messages1 = mock.requests[1]?.body.messages as Array<Record<string, string>>
    assert.ok(messages1[0]?.content.includes('CTF 推理顾问'))
    assert.ok(messages1[1]?.content.includes('背景摘要'))
  } finally {
    await mock.close()
  }
})

test('dialogue: organizer failure still runs reasoning with sanitized context', async () => {
  const mock = await startMock((_req, index) =>
    index === 0
      ? { status: 500, body: { error: 'boom' } }
      : {
          body: chatResponse(
            JSON.stringify({ suggestions: [{ text: 's', rationale: 'r' }] }),
          ),
        },
  )
  try {
    const service = new DialogueService({
      base_url: mock.url,
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 10,
    })
    const outcome = await service.consult({
      question: 'q',
      context: 'context body',
      share: defaultSharePolicy(),
    })
    assert.equal(outcome.status, 'ok')
    assert.equal(outcome.steps[0]?.status, 'error')
    assert.ok(outcome.steps[0]?.error?.includes('背景整理模型调用失败'))
    assert.equal(outcome.steps[1]?.status, 'ok')
    assert.ok(outcome.error?.includes('背景整理环节失败'))
    assert.equal(outcome.suggestions.length, 1)
    assert.equal(mock.requests.length, 2)
    const second = mock.requests[1]?.body.messages as Array<Record<string, string>>
    assert.ok(second[1]?.content.includes('context body'))
  } finally {
    await mock.close()
  }
})

test('dialogue: reasoning failure and invalid JSON preserve step diagnostics', async () => {
  for (const scenario of ['http500', 'badjson'] as const) {
    const mock = await startMock((_req, index) => {
      if (index === 0) return { body: chatResponse('ok') }
      if (scenario === 'http500') return { status: 500, body: {} }
      return { body: chatResponse('```json\n{"suggestions":[{"text":"a"}]}\n```') }
    })
    try {
      const service = new DialogueService({
        base_url: mock.url,
        small_model: 'small',
        reasoning_model: 'reason',
        timeout_secs: 10,
      })
      const outcome = await service.consult({ question: 'q', context: 'c' })
      assert.equal(outcome.status, 'error')
      assert.equal(outcome.suggestions.length, 0)
      assert.equal(outcome.steps[1]?.status, 'error')
      assert.ok(outcome.error?.includes('推理'))
      if (scenario === 'badjson') {
        assert.ok(outcome.steps[1]?.error?.includes('必须是非空字符串'))
      }
    } finally {
      await mock.close()
    }
  }
})

test('dialogue: unconfigured and fully redacted inputs do not call model', async () => {
  const unconfigured = new DialogueService({ timeout_secs: 10 })
  assert.equal(unconfigured.isConfigured(), false)
  const outcome = await unconfigured.consult({ question: 'q', context: 'c' })
  assert.equal(outcome.status, 'unconfigured')
  assert.equal(outcome.steps.length, 2)
  assert.ok(outcome.error?.includes('对话服务未配置'))

  const mock = await startMock(() => ({ body: chatResponse('unexpected') }))
  try {
    const service = new DialogueService({
      base_url: mock.url,
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 10,
    })
    const redacted = await service.consult({
      question: 'secret=secretvalue',
      context: 'flag{only_candidate}',
      share: defaultSharePolicy(),
    })
    assert.equal(redacted.status, 'error')
    assert.ok(redacted.error?.includes('未调用模型'))
    assert.equal(mock.requests.length, 0)
  } finally {
    await mock.close()
  }
})

test('dialogue: accepts markdown fenced JSON and caps suggestions/refs', async () => {
  const suggestions = Array.from({ length: 40 }, (_, i) => ({
    text: `s${i}`,
    rationale: 'r',
    evidence_refs: Array.from({ length: 25 }, (_, j) => `ref-${i}-${j}`),
  }))
  const mock = await startMock((_req, index) => ({
    body:
      index === 0
        ? chatResponse('summary')
        : chatResponse('```json\n' + JSON.stringify({ suggestions }) + '\n```'),
  }))
  try {
    const service = new DialogueService({
      base_url: mock.url,
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 10,
    })
    const outcome = await service.consult({ question: 'q', context: 'c' })
    assert.equal(outcome.status, 'ok')
    assert.equal(outcome.suggestions.length, 32)
    assert.equal(outcome.suggestions[0]?.evidence_refs.length, 20)
  } finally {
    await mock.close()
  }
})

test('dialogue: base_url root normalization adds /v1 only when no path is configured', async () => {
  // Unit-level contract requested by CTF2: root base URLs get /v1, explicit
  // /v1 or custom non-root paths are preserved.
  assert.equal(normalizeDialogueBaseUrl('https://host'), 'https://host/v1')
  assert.equal(normalizeDialogueBaseUrl('https://host/'), 'https://host/v1')
  assert.equal(normalizeDialogueBaseUrl('https://host/v1'), 'https://host/v1')
  assert.equal(normalizeDialogueBaseUrl('https://host/v1/'), 'https://host/v1')
  assert.equal(normalizeDialogueBaseUrl('https://host/api'), 'https://host/api')
  assert.equal(normalizeDialogueBaseUrl('https://host/api/'), 'https://host/api')
  assert.throws(() => normalizeDialogueBaseUrl('not a url'), /base_url/)
  // legacy_dialogue chat URL: root goes to /v1/chat/completions, custom prefix stays.
  assert.equal(normalizeChatUrl('https://host', 'legacy_dialogue'), 'https://host/v1/chat/completions')
  assert.equal(normalizeChatUrl('https://host/', 'legacy_dialogue'), 'https://host/v1/chat/completions')
  assert.equal(normalizeChatUrl('https://host/v1', 'legacy_dialogue'), 'https://host/v1/chat/completions')
  assert.equal(normalizeChatUrl('https://host/api', 'legacy_dialogue'), 'https://host/api/chat/completions')
  // Provider (openai_compatible) URL semantics are untouched by the dialogue fix.
  assert.equal(normalizeChatUrl('https://host', 'openai_compatible'), 'https://host/v1/chat/completions')
  assert.equal(normalizeChatUrl('https://host/api', 'openai_compatible'), 'https://host/api/v1/chat/completions')
  // routerFromDialogueConfig normalizes only the legacy dialogue base URL.
  const router = routerFromDialogueConfig({
    base_url: 'https://host',
    small_model: 'small',
    reasoning_model: 'reason',
    timeout_secs: 5,
  })
  const internal = router as unknown as { providers: Record<string, { base_url: string }> }
  assert.equal(internal.providers['openai-compatible']?.base_url, 'https://host/v1')
  // Invalid URLs still surface at request time instead of throwing during setup.
  assert.doesNotThrow(() =>
    routerFromDialogueConfig({
      base_url: 'not-a-url',
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 5,
    }),
  )

  // Black-box: a root base URL (the CTF2 failure mode) must reach /v1/chat/completions.
  const mock = await startMock((_req, index) => ({
    body:
      index === 0
        ? chatResponse('summary')
        : chatResponse(JSON.stringify({ suggestions: [{ text: 's', rationale: 'r' }] })),
  }))
  try {
    const service = new DialogueService({
      base_url: mock.root,
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 10,
    })
    const outcome = await service.consult({ question: 'q', context: 'c' })
    assert.equal(outcome.status, 'ok')
    assert.equal(mock.requests.length, 2)
    assert.equal(mock.requests[0]?.path, '/v1/chat/completions')
    assert.equal(mock.requests[1]?.path, '/v1/chat/completions')
  } finally {
    await mock.close()
  }

  // Black-box: custom non-root path stays as configured (no extra /v1).
  const mockApi = await startMock((_req, index) => ({
    body:
      index === 0
        ? chatResponse('summary')
        : chatResponse(JSON.stringify({ suggestions: [{ text: 's', rationale: 'r' }] })),
  }))
  try {
    const service = new DialogueService({
      base_url: `${mockApi.root}/api`,
      small_model: 'small',
      reasoning_model: 'reason',
      timeout_secs: 10,
    })
    const outcome = await service.consult({ question: 'q', context: 'c' })
    assert.equal(outcome.status, 'ok')
    assert.equal(mockApi.requests[0]?.path, '/api/chat/completions')
    assert.equal(mockApi.requests[1]?.path, '/api/chat/completions')
  } finally {
    await mockApi.close()
  }
})
