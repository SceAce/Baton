import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import { apply, maybeAutoStartEmbedding } from '../src/index.ts'

test('plugin: registers the baton tools and status works from embedded KB with no network', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-plugin-'))
  try {
    const registered: Array<Record<string, unknown>> = []
    const ctx = {
      tools: {
        register(tool: Record<string, unknown>) {
          registered.push(tool)
          return () => {}
        },
      },
      get() {
        return undefined
      },
    }
    apply(ctx as never, { configDir: dir })
    assert.deepEqual(
      registered.map(tool => tool.name),
      [
        'baton_fingerprint_status',
        'baton_fingerprint_match',
        'baton_fingerprint_peek',
        'baton_kb_resolve_reference',
        'baton_dialogue_ask',
        'baton_search',
        'baton_tools_list',
        'baton_tool_run',
      ],
    )
    for (const tool of registered) {
      assert.equal(typeof tool.execute, 'function')
      assert.equal(typeof tool.description, 'string')
      assert.equal(typeof (tool.output as { render?: unknown }).render, 'function')
      const parameters = tool.parameters as Record<string, unknown>
      assert.equal(parameters.type, 'object')
      assert.equal(typeof parameters.properties, 'object')
    }
    const runToolDef = registered.find(tool => tool.name === 'baton_tool_run')!
    const runParams = runToolDef.parameters as {
      type: string
      properties: Record<string, Record<string, unknown>>
      required?: string[]
    }
    assert.deepEqual(runParams.required, ['name', 'input'])
    assert.equal(runParams.properties.name?.required, undefined)
    assert.equal(runParams.properties.input?.additionalProperties, true)
    const statusTool = registered.find(tool => tool.name === 'baton_fingerprint_status')!
    const status = (await (statusTool.execute as (args: unknown) => Promise<Record<string, unknown>>)({})) as Record<string, unknown>
    assert.equal(status.ok, true)
    assert.equal((status.status as Record<string, unknown>).state, 'legacy_embedded')
    assert.equal((status.status as Record<string, unknown>).entries, 16)
    const render = (statusTool.output as { render: (a: unknown, v: unknown) => Array<{ text: string }> }).render
    const rendered = render({}, status)
    assert.equal(rendered.length, 1)
    assert.ok(rendered[0]?.text.includes('legacy_embedded'))

    const toolsListTool = registered.find(tool => tool.name === 'baton_tools_list')!
    const list = await (toolsListTool.execute as (args: unknown) => Promise<Record<string, unknown>>)({}) as Record<string, unknown>
    assert.equal(list.count, 9)
    const fingerprintView = (list.tools as Array<Record<string, unknown>>).find(t => t.name === 'fingerprint')
    assert.equal(fingerprintView?.available, true)

    const matchTool = registered.find(tool => tool.name === 'baton_fingerprint_match')!
    const matched = await (matchTool.execute as (args: unknown) => Promise<Record<string, unknown>>)({
      text: 'base64 hex unicode encoding',
    }) as Record<string, unknown>
    assert.equal(matched.status, 'ok')
    assert.ok((matched.candidates as unknown[]).length > 0)
    assert.equal(matched.external_calls, 0)

    const resolveTool = registered.find(tool => tool.name === 'baton_kb_resolve_reference')!
    const forbidden = await (resolveTool.execute as (args: unknown) => Promise<Record<string, unknown>>)({
      ref_id: 'r1',
      kb_id: 'kb-a',
      release_id: 'r1',
    }) as Record<string, unknown>
    assert.equal(forbidden.status, 'forbidden')

    const dialogueTool = registered.find(tool => tool.name === 'baton_dialogue_ask')!
    const dialogue = await (dialogueTool.execute as (args: unknown) => Promise<Record<string, unknown>>)({
      question: 'what next?',
      context: 'notes',
    }) as Record<string, unknown>
    assert.equal(dialogue.status, 'unconfigured')

    // Tool run with a configured CLI tool in configDir/tools.toml.
    writeFileSync(
      join(dir, 'tools.toml'),
      `[cli_tools.echoer]\ntitle = "Echo"\ndescription = "Echo"\npath = "/bin/echo"\nargs_template = "{msg}"\n\n[cli_tools.pwd]\ntitle = "Pwd"\ndescription = "Print working directory"\npath = "/bin/pwd"\nargs_template = ""\n`,
    )
    apply(ctx as never, { configDir: dir })
    const secondBatch = registered.slice(8)
    const runTool = secondBatch.find(tool => tool.name === 'baton_tool_run')!
    const ran = await (runTool.execute as (args: unknown, exec: unknown) => Promise<Record<string, unknown>>)(
      { name: 'echoer', input: { msg: 'hi there' } },
      { agent: undefined },
    ) as Record<string, unknown>
    assert.equal(ran.ok, true)
    assert.equal(ran.stdout, 'hi there\n')

    const wdCtx = {
      tools: { register: (tool: Record<string, unknown>) => registered.push(tool) },
      get(name: string) {
        if (name === 'workingDirectory') {
          return { get: () => dir }
        }
        return undefined
      },
    }
    apply(wdCtx as never, { configDir: dir })
    const wdBatch = registered.slice(16)
    const wdRun = wdBatch.find(tool => tool.name === 'baton_tool_run')!
    const pwdResult = await (wdRun.execute as (args: unknown, exec: unknown) => Promise<Record<string, unknown>>)(
      { name: 'pwd', input: {} },
      { agent: { session: {} } },
    ) as Record<string, unknown>
    assert.equal(pwdResult.ok, true)
    assert.equal(String(pwdResult.stdout).trim(), dir)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('plugin: loads config.toml from configDir and reports fingerprint errors explicitly', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-plugin-cfg-'))
  try {
    writeFileSync(
      join(dir, 'config.toml'),
      `[fingerprint]\nmode = "local"\nkb_path = "missing.jsonl"\n`,
    )
    const registered: Array<Record<string, unknown>> = []
    apply(
      { tools: { register: (tool: Record<string, unknown>) => registered.push(tool) }, get: () => undefined } as never,
      { configDir: dir },
    )
    const statusTool = registered.find(tool => tool.name === 'baton_fingerprint_status')!
    const status = await (statusTool.execute as (a: unknown) => Promise<Record<string, unknown>>)({}) as Record<string, unknown>
    assert.equal(status.ok, false)
    assert.equal((status.status as Record<string, unknown>).state, 'error')
    const matchTool = registered.find(tool => tool.name === 'baton_fingerprint_match')!
    const failed = await (matchTool.execute as (a: unknown) => Promise<Record<string, unknown>>)({
      text: 'anything',
    }) as Record<string, unknown>
    assert.equal(failed.status, 'error')
    assert.ok(String(failed.error).includes('无法加载指纹知识库'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('plugin: [dialogue] legacy fields configure dialogue without roles', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-plugin-dialogue-'))
  let calls = 0
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    let raw = ''
    req.on('data', chunk => {
      raw += chunk
    })
    req.on('end', () => {
      calls += 1
      res.setHeader('content-type', 'application/json')
      const content =
        calls === 1
          ? '背景摘要'
          : JSON.stringify({ suggestions: [{ text: '尝试分析 Base64', rationale: '资料提到编码' }] })
      res.end(
        JSON.stringify({
          choices: [{ message: { content }, finish_reason: 'stop' }],
          usage: { prompt_tokens: 3, completion_tokens: 2 },
        }),
      )
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (!address || typeof address === 'string') throw new Error('no address')
  try {
    writeFileSync(
      join(dir, 'config.toml'),
      `[dialogue]
timeout_secs = 5
base_url = "http://127.0.0.1:${address.port}/v1"
small_model = "small"
reasoning_model = "reason"
`,
    )
    const registered: Array<Record<string, unknown>> = []
    apply(
      { tools: { register: (tool: Record<string, unknown>) => registered.push(tool) }, get: () => undefined } as never,
      { configDir: dir },
    )
    const dialogueTool = registered.find(tool => tool.name === 'baton_dialogue_ask')!
    const outcome = await (dialogueTool.execute as (a: unknown) => Promise<Record<string, unknown>>)({
      question: '下一步？',
      context: 'notes',
    }) as Record<string, unknown>
    assert.equal(outcome.status, 'ok')
    assert.equal(calls, 2)
    assert.equal((outcome.suggestions as Array<Record<string, unknown>>)[0]?.text, '尝试分析 Base64')
  } finally {
    await new Promise<void>(resolve => server.close(() => resolve()))
    rmSync(dir, { recursive: true, force: true })
  }
})

test('plugin: contributes a system-prompt guidance section through ctx.inject', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-guidance-'))
  try {
    const sections: Array<{ name: string; order: number; text: unknown; interpolate?: boolean }> = []
    let injectedDeps: string[] | undefined
    const ctx = {
      tools: { register: () => () => {} },
      get: () => undefined,
      effect: (fn: () => () => void) => fn(),
      inject(deps: string[], callback: (child: unknown) => unknown) {
        injectedDeps = deps
        // Only the systemPrompt injection is exercised here; webServer is absent.
        if (!deps.includes('systemPrompt')) return () => {}
        const dispose = callback({
          systemPrompt: {
            section(section: { name: string; order: number; text: unknown; interpolate?: boolean }) {
              sections.push(section)
              return () => {}
            },
          },
        })
        return dispose
      },
    }
    apply(ctx as never, { configDir: dir })
    assert.deepEqual(injectedDeps, ['systemPrompt'])
    assert.equal(sections.length, 1)
    const section = sections[0]!
    assert.equal(section.name, 'baton-layers:routing')
    assert.equal(typeof section.text, 'function')
    const rendered = (section.text as (c: unknown) => string)({})
    assert.ok(rendered.includes('baton_fingerprint_match'))
    assert.ok(rendered.includes('baton_dialogue_ask'))
    assert.ok(rendered.includes('baton_tool_run'))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('plugin: guidance honors guidance.enabled=false from config.toml', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-guidance-off-'))
  try {
    writeFileSync(join(dir, 'config.toml'), '[guidance]\nenabled = false\n')
    const sections: Array<{ text: unknown }> = []
    const ctx = {
      tools: { register: () => () => {} },
      get: () => undefined,
      effect: (fn: () => () => void) => fn(),
      inject(deps: string[], callback: (child: unknown) => unknown) {
        if (!deps.includes('systemPrompt')) return () => {}
        callback({ systemPrompt: { section: (s: { text: unknown }) => { sections.push(s); return () => {} } } })
        return () => {}
      },
    }
    apply(ctx as never, { configDir: dir })
    assert.equal(sections.length, 1)
    assert.equal((sections[0]!.text as (c: unknown) => string)({}), '')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('plugin: maybeAutoStartEmbedding only schedules auto-start for local_model with matching endpoint', async () => {
  const calls: number[] = []
  const runtime = (mode: string, autoStart: boolean, baseUrl: string, port = 8090) => ({
    config: {
      fingerprint: { mode, base_url: baseUrl },
      embedding_service: {
        enabled: true,
        auto_start: autoStart,
        host: '127.0.0.1',
        port,
        extra_args: [],
        start_timeout_secs: 30,
      },
    },
    embeddingService: {
      ensureStarted: async () => {
        calls.push(1)
        return { result: 'started' as const }
      },
    },
  })
  assert.equal(maybeAutoStartEmbedding(runtime('local_model', true, 'http://127.0.0.1:8090/v1') as never), true)
  assert.equal(maybeAutoStartEmbedding(runtime('local_model', false, 'http://127.0.0.1:8090/v1') as never), false)
  assert.equal(maybeAutoStartEmbedding(runtime('local', true, 'http://127.0.0.1:8090/v1') as never), false)
  assert.equal(maybeAutoStartEmbedding(runtime('local_model', true, 'http://127.0.0.1:9999/v1') as never), false)
  // A throwing scheduler must not escape into plugin apply().
  const throwing = {
    config: runtime('local_model', true, 'http://127.0.0.1:8090/v1').config,
    embeddingService: {
      ensureStarted: () => {
        throw new Error('boom')
      },
    },
  }
  assert.equal(maybeAutoStartEmbedding(throwing as never), false)
  // Let the scheduled microtasks settle so the successful call is observed.
  await new Promise(resolve => setTimeout(resolve, 10))
  assert.equal(calls.length, 1)
})
