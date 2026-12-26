import test from 'node:test'
import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { buildState, registerPanelRoutes, updateConfig, updateTools } from '../src/panel.ts'
import { createRuntimeHolder, reloadRuntime, type RuntimeHolder } from '../src/runtime.ts'

function makeHolder(): { dir: string; holder: RuntimeHolder; cleanup: () => void } {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-panel-'))
  writeFileSync(
    join(dir, 'config.toml'),
    `[server]
bind = "127.0.0.1:8787"

[fingerprint]
mode = "local"
kb_path = "data/knowledge.jsonl"
min_score = 0.3

[search]
provider = "searxng"
base_url = "http://127.0.0.1:9/searx"

[dialogue]
timeout_secs = 30

[providers.local]
kind = "openai_compatible"
base_url = "http://127.0.0.1:8080/v1"
api_key = "very-secret-key-value"
timeout_secs = 60

[models.m1]
provider = "local"
model = "model-1"
temperature = 0.2

[pools.main]
members = ["m1"]

[roles]
dialogue_organizer = "m1"
dialogue_reasoning = "main"
`,
  )
  writeFileSync(
    join(dir, 'tools.toml'),
    `[settings]
disabled_builtins = []

[cli_tools.echoer]
title = "Echo"
description = "Echo"
path = "/bin/echo"
args_template = "{msg}"

[cli_tools.remote_keep]
title = "Remote"
description = "Remote"
scope = "remote"
path = "/usr/bin/nmap"
args_template = "{target}"
ssh_host = "box"

[mcp_servers.fs]
transport = "stdio"
`,
  )
  const holder = createRuntimeHolder(dir)
  return { dir, holder, cleanup: () => rmSync(dir, { recursive: true, force: true }) }
}

test('panel: buildState exposes full status but never leaks saved secrets', async () => {
  const { holder, cleanup } = makeHolder()
  try {
    reloadRuntime(holder)
    const state = await buildState(holder)
    const serialized = JSON.stringify(state)
    assert.equal(serialized.includes('very-secret-key-value'), false)
    assert.equal(serialized.includes('api_key"'), false)
    assert.equal(state.fingerprint.config.api_key_configured, false)
    assert.equal(state.fingerprint.status.state, 'legacy_embedded')
    assert.equal(state.search.provider, 'searxng')
    assert.equal(state.search.configured, true)
    assert.equal(state.dialogue.configured, true)
    assert.equal(state.tools.cli_tools.length, 1)
    assert.equal(state.tools.cli_tools[0]?.id, 'echoer')
    assert.ok(state.tools.warnings.some(w => w.includes('remote_keep')))
    assert.equal(state.models.providers[0]?.api_key_configured, true)
    assert.equal(state.models.models[0]?.id, 'm1')
    assert.deepEqual(state.models.pools[0]?.members, ['m1'])
    assert.equal(state.models.role_status.dialogue_organizer.ok, true)
    assert.equal(state.files.config.exists, true)
  } finally {
    cleanup()
  }
})

test('panel: updateConfig preserves secrets unless replaced/cleared and preserves unknown sections', async () => {
  const { dir, holder, cleanup } = makeHolder()
  try {
    const next = await updateConfig(holder, {
      fingerprint: { mode: 'local', min_score: 0.42, fusion: true, api_key: 'new-fp-secret' },
      search: { provider: 'deepseek', base_url: 'https://api.deepseek.com/v1', api_key: 'new-search-secret', count: 8 },
      dialogue: { timeout_secs: 45 },
      providers: [
        {
          id: 'local',
          kind: 'openai_compatible',
          base_url: 'http://127.0.0.1:8081/v1',
          timeout_secs: 30,
          api_key_env: 'LOCAL_KEY_ENV',
        },
        { id: 'second', kind: 'openai_compatible', base_url: 'http://127.0.0.1:8082/v1', timeout_secs: 20, api_key: 'second-secret' },
      ],
      models: [
        { id: 'm1', provider: 'second', model: 'model-x', temperature: 0.5, max_tokens: 1000, reasoning_effort: 'high', timeout_secs: 40 },
      ],
      pools: [{ id: 'main', members: ['m1'] }],
      roles: { dialogue_organizer: 'm1', dialogue_reasoning: 'm1', workflow_main: null },
    })
    const serialized = JSON.stringify(next)
    assert.equal(serialized.includes('new-fp-secret'), false)
    assert.equal(serialized.includes('new-search-secret'), false)
    assert.equal(serialized.includes('second-secret'), false)
    assert.equal(next.fingerprint.config.min_score, 0.42)
    assert.equal(next.fingerprint.config.fusion, true)
    assert.equal(next.search.config.provider, 'deepseek')
    assert.equal(next.search.config.count, 8)
    assert.equal(next.dialogue.config.timeout_secs, 45)

    const text = readFileSync(join(dir, 'config.toml'), 'utf8')
    assert.ok(text.includes('[server]'))
    assert.ok(text.includes('bind = "127.0.0.1:8787"'))
    assert.ok(text.includes('new-fp-secret'))
    assert.ok(text.includes('new-search-secret'))
    // Existing provider api_key is preserved when no replacement/clear is sent.
    assert.ok(text.includes('very-secret-key-value'))
    assert.ok(text.includes('second-secret'))
    assert.ok(text.includes('api_key_env = "LOCAL_KEY_ENV"'))
    assert.equal(holder.runtime.config.models.m1?.provider, 'second')
    assert.equal(holder.runtime.config.models.m1?.reasoning_effort, 'high')

    const cleared = await updateConfig(holder, {
      fingerprint: { clear_api_key: true },
      providers: [
        { id: 'local', base_url: 'http://127.0.0.1:8081/v1', clear_api_key: true },
        { id: 'second', base_url: 'http://127.0.0.1:8082/v1', timeout_secs: 20 },
      ],
    })
    assert.ok(cleared.ok)
    const clearedText = readFileSync(join(dir, 'config.toml'), 'utf8')
    assert.equal(clearedText.includes('new-fp-secret'), false)
    assert.equal(clearedText.includes('very-secret-key-value'), false)
    assert.equal(clearedText.includes('second-secret'), true)
  } finally {
    cleanup()
  }
})

test('panel: invalid config update rolls back the file and runtime', async () => {
  const { dir, holder, cleanup } = makeHolder()
  try {
    const before = readFileSync(join(dir, 'config.toml'), 'utf8')
    await assert.rejects(() => updateConfig(holder, { fingerprint: { mode: 'invalid-mode' } }), /mode 非法/)
    assert.equal(readFileSync(join(dir, 'config.toml'), 'utf8'), before)

    // Valid TOML but semantically invalid load (provider URL is validated by loader).
    await assert.rejects(() => updateConfig(holder, {
      providers: [{ id: 'bad', base_url: 'not-a-url' }],
    }), /http\/https/)
    assert.equal(readFileSync(join(dir, 'config.toml'), 'utf8'), before)
    assert.equal(holder.runtime.config.fingerprint.mode, 'local')
  } finally {
    cleanup()
  }
})

test('panel: updateTools saves local tools, keeps remote entries and reloads catalog', async () => {
  const { dir, holder, cleanup } = makeHolder()
  try {
    const next = await updateTools(holder, {
      settings: { disabled_builtins: ['search', 'remote_probe'] },
      cli_tools: [
        { id: 'echoer', title: 'Echo 2', description: 'Echo updated', path: '/bin/echo', args_template: '{msg}', timeout_secs: 5, requires_materials: false, enabled: true, tags: ['a', 'b'] },
        { id: 'pwd', title: 'Pwd', description: 'Print cwd', path: '/bin/pwd', args_template: '', timeout_secs: 5, requires_materials: false, enabled: true, tags: [] },
      ],
    })
    assert.deepEqual(next.tools.disabled_builtins, ['search', 'remote_probe'])
    assert.deepEqual(next.tools.cli_tools.map(t => t.id).sort(), ['echoer', 'pwd'])
    const text = readFileSync(join(dir, 'tools.toml'), 'utf8')
    assert.ok(text.includes('[cli_tools.remote_keep]'))
    assert.ok(text.includes('[mcp_servers.fs]'))
    assert.ok(text.includes('Echo updated'))
    assert.equal(holder.runtime.tools.findByName('echoer')?.title, 'Echo 2')
    assert.equal(holder.runtime.tools.findByName('search')?.enabled, false)

    await assert.rejects(() => updateTools(holder, {
      cli_tools: [{ id: 'remote', title: 'R', description: 'R', scope: 'remote', path: '/bin/echo', args_template: 'x' }],
    }), /仅支持本地工具/)
  } finally {
    cleanup()
  }
})

test('panel: web route enforces owner principal and routes JSON requests', async () => {
  const { holder, cleanup } = makeHolder()
  try {
    let route: { handler: (req: any, res: any, peer?: any) => Promise<void> } | undefined
    const webCtx = {
      effect(fn: () => () => void) { return fn() },
      webServer: {
        register(r: { handler: (req: any, res: any, peer?: any) => Promise<void> }) {
          route = r
          return () => {}
        },
      },
    }
    registerPanelRoutes(webCtx, holder)
    assert.ok(route)

    function invoke(method: string, url: string, peer: unknown, body?: unknown) {
      return new Promise<{ status: number; body: Record<string, unknown> }>((resolve, reject) => {
        const req: any = new EventEmitter()
        req.method = method
        req.url = url
        req.headers = body !== undefined ? { 'content-type': 'application/json' } : {}
        const res: any = {
          statusCode: 200,
          headers: {},
          setHeader(k: string, v: string) { this.headers[k] = v },
          end(data: string) {
            try {
              resolve({ status: this.statusCode, body: JSON.parse(data) })
            } catch (error) {
              reject(error)
            }
          },
        }
        const promise = route!.handler(req, res, peer)
        if (body !== undefined) {
          req.emit('data', Buffer.from(JSON.stringify(body)))
        }
        req.emit('end')
        void promise
      })
    }

    const forbidden = await invoke('GET', '/baton-layers/api/state', { principal: { kind: 'guest' } })
    assert.equal(forbidden.status, 403)

    const state = await invoke('GET', '/baton-layers/api/state', { principal: { kind: 'owner' } })
    assert.equal(state.status, 200)
    assert.equal(state.body.ok, true)
    assert.ok(state.body.configDir)

    const preview = await invoke('POST', '/baton-layers/api/tools/preview', { principal: { kind: 'owner' } }, {
      name: 'echoer',
      input: { msg: 'hello world' },
    })
    assert.equal(preview.status, 200)
    assert.equal(preview.body.ok, true)
    assert.equal(preview.body.command, `'/bin/echo' 'hello world'`)

    const missing = await invoke('GET', '/baton-layers/api/nope', { principal: { kind: 'owner' } })
    assert.equal(missing.status, 404)

    // Sessions get isolated observer buckets through the panel API.
    const ingestA = await invoke('POST', '/baton-layers/api/observer/ingest', { principal: { kind: 'owner' } }, {
      text: 'flag{api_session_a}', session_id: 'sess-a',
    })
    assert.equal(ingestA.status, 200)
    const ingestB = await invoke('POST', '/baton-layers/api/observer/ingest', { principal: { kind: 'owner' } }, {
      text: 'flag{api_session_b}', session_id: 'sess-b',
    })
    assert.equal(ingestB.status, 200)

    const stateA = await invoke('GET', '/baton-layers/api/state?session=sess-a', { principal: { kind: 'owner' } })
    assert.equal(stateA.status, 200)
    assert.equal((stateA.body.observer as { session_id?: string }).session_id, 'sess-a')
    assert.deepEqual(
      ((stateA.body.observer as { candidates: Array<{ value: string }> }).candidates).map(c => c.value),
      ['flag{api_session_a}'],
    )
    const observerAll = await invoke('GET', '/baton-layers/api/observer', { principal: { kind: 'owner' } })
    assert.equal(observerAll.status, 200)
    assert.equal((observerAll.body.counts as { total: number }).total, 2)

    // Clearing on the aggregate view must clear every bucket, not just _global.
    const clearedAll = await invoke('POST', '/baton-layers/api/observer/clear', { principal: { kind: 'owner' } }, { all: true })
    assert.equal(clearedAll.status, 200)
    assert.equal((clearedAll.body.counts as { total: number }).total, 0)
    const observerAfter = await invoke('GET', '/baton-layers/api/observer', { principal: { kind: 'owner' } })
    assert.equal((observerAfter.body.counts as { total: number }).total, 0)
  } finally {
    cleanup()
  }
})

test('panel: updateConfig persists [guidance] and [embedding_service] sections', async () => {
  const { dir, holder, cleanup } = makeHolder()
  try {
    const next = await updateConfig(holder, {
      guidance: { enabled: false, extra: '项目内优先 angr' },
      embedding_service: { host: 'localhost', port: 8091, auto_start: false, script_path: '/tmp/serve.py', python_path: '/tmp/python', start_timeout_secs: 30 },
    })
    const text = readFileSync(join(dir, 'config.toml'), 'utf8')
    assert.ok(text.includes('[guidance]'))
    assert.ok(text.includes('enabled = false'))
    assert.ok(text.includes('项目内优先 angr'))
    assert.ok(text.includes('[embedding_service]'))
    assert.ok(text.includes('port = 8091'))
    assert.ok(text.includes('auto_start = false'))
    assert.equal(holder.runtime.config.guidance.enabled, false)
    assert.equal(holder.runtime.config.guidance.extra, '项目内优先 angr')
    assert.equal(holder.runtime.config.embedding_service.port, 8091)
    assert.equal(holder.runtime.config.embedding_service.auto_start, false)
    assert.equal(holder.runtime.config.embedding_service.host, 'localhost')
    assert.equal(next.guidance.enabled, false)
    assert.equal(next.fingerprint.service_config.port, 8091)

    await assert.rejects(
      () => updateConfig(holder, { guidance: { enabled: 'yes' } }),
      /guidance.enabled 必须是布尔值/,
    )
    await assert.rejects(
      () => updateConfig(holder, { embedding_service: { host: '0.0.0.0' } }),
      /loopback/,
    )
  } finally {
    cleanup()
  }
})

test('panel: observer aggregate view merges duplicate values and decision propagates', async () => {
  const { holder, cleanup } = makeHolder()
  try {
    let route: { handler: (req: any, res: any, peer?: any) => Promise<void> } | undefined
    const webCtx = {
      effect(fn: () => () => void) { return fn() },
      webServer: {
        register(r: { handler: (req: any, res: any, peer?: any) => Promise<void> }) {
          route = r
          return () => {}
        },
      },
    }
    registerPanelRoutes(webCtx, holder)
    assert.ok(route)
    function invoke(method: string, url: string, peer: unknown, body?: unknown) {
      return new Promise<{ status: number; body: Record<string, unknown> }>((resolve, reject) => {
        const req: any = new EventEmitter()
        req.method = method
        req.url = url
        req.headers = body !== undefined ? { 'content-type': 'application/json' } : {}
        const res: any = {
          statusCode: 200,
          headers: {},
          setHeader(k: string, v: string) { this.headers[k] = v },
          end(data: string) {
            try { resolve({ status: this.statusCode, body: JSON.parse(data) }) } catch (error) { reject(error) }
          },
        }
        const promise = route!.handler(req, res, peer)
        if (body !== undefined) req.emit('data', Buffer.from(JSON.stringify(body)))
        req.emit('end')
        void promise
      })
    }
    const owner = { principal: { kind: 'owner' } }
    const value = 'DASCTF{panel_shared_value}'
    for (const session of ['sess-a', 'sess-b']) {
      const ingest = await invoke('POST', '/baton-layers/api/observer/ingest', owner, { text: `found ${value}`, session_id: session })
      assert.equal(ingest.status, 200)
      assert.equal((ingest.body.counts as { total: number }).total, 1)
    }
    const all = await invoke('GET', '/baton-layers/api/observer', owner)
    assert.equal(all.status, 200)
    assert.equal((all.body.counts as { total: number }).total, 1)
    const candidates = all.body.candidates as Array<{ id: string; status: string; sources: unknown[] }>
    assert.equal(candidates.length, 1)
    assert.equal(candidates[0]?.sources.length, 2)
    const id = candidates[0]!.id

    // Aggregate decision (no session) confirms both buckets.
    const decided = await invoke('POST', '/baton-layers/api/observer/decision', owner, { id, status: 'confirmed' })
    assert.equal(decided.status, 200)
    assert.equal((decided.body.counts as { confirmed: number }).confirmed, 1)
    const viewA = await invoke('GET', '/baton-layers/api/observer?session=sess-a', owner)
    const viewB = await invoke('GET', '/baton-layers/api/observer?session=sess-b', owner)
    assert.equal((viewA.body.candidates as Array<{ status: string }>)[0]?.status, 'confirmed')
    assert.equal((viewB.body.candidates as Array<{ status: string }>)[0]?.status, 'confirmed')

    // Pinned decision only changes the named bucket.
    const pinned = await invoke('POST', '/baton-layers/api/observer/decision?session=sess-a', owner, {
      id, status: 'excluded', session_id: 'sess-a',
    })
    assert.equal(pinned.status, 200)
    const afterA = await invoke('GET', '/baton-layers/api/observer?session=sess-a', owner)
    const afterB = await invoke('GET', '/baton-layers/api/observer?session=sess-b', owner)
    assert.equal((afterA.body.candidates as Array<{ status: string }>)[0]?.status, 'excluded')
    assert.equal((afterB.body.candidates as Array<{ status: string }>)[0]?.status, 'confirmed')
  } finally {
    cleanup()
  }
})

test('panel: observer summary and session creation metadata power the sidebar flags', async () => {
  const { holder, cleanup } = makeHolder()
  try {
    let route: { handler: (req: any, res: any, peer?: any) => Promise<void> } | undefined
    const webCtx = {
      effect(fn: () => () => void) { return fn() },
      get(key: string) {
        if (key !== 'sessionPersistence') return undefined
        return {
          async list() {
            return [
              { header: { id: 'session-created-a', createdAt: 1_700_000_000_000 } },
              { header: { id: 'session-created-b', createdAt: 1_700_000_100_000 } },
            ]
          },
        }
      },
      webServer: {
        register(r: { handler: (req: any, res: any, peer?: any) => Promise<void> }) {
          route = r
          return () => {}
        },
      },
    }
    registerPanelRoutes(webCtx, holder)
    assert.ok(route)
    function invoke(method: string, url: string, peer: unknown, body?: unknown) {
      return new Promise<{ status: number; body: Record<string, unknown> }>((resolve, reject) => {
        const req: any = new EventEmitter()
        req.method = method
        req.url = url
        req.headers = body !== undefined ? { 'content-type': 'application/json' } : {}
        const res: any = {
          statusCode: 200,
          headers: {},
          setHeader(k: string, v: string) { this.headers[k] = v },
          end(data: string) {
            try { resolve({ status: this.statusCode, body: JSON.parse(data) }) } catch (error) { reject(error) }
          },
        }
        const promise = route!.handler(req, res, peer)
        if (body !== undefined) req.emit('data', Buffer.from(JSON.stringify(body)))
        req.emit('end')
        void promise
      })
    }
    const owner = { principal: { kind: 'owner' } }
    await invoke('POST', '/baton-layers/api/observer/ingest', owner, {
      text: 'flag{summary_a}', session_id: 'session-created-a',
    })
    await invoke('POST', '/baton-layers/api/observer/ingest', owner, {
      text: 'flag{summary_b}', session_id: 'session-created-b',
    })

    const summary = await invoke('GET', '/baton-layers/api/observer/summary', owner)
    assert.equal(summary.status, 200)
    assert.equal((summary.body.counts as { pending: number }).pending, 2)
    const sessions = summary.body.sessions as Array<{ session_id: string; pending_candidates: Array<{ value: string }> }>
    const a = sessions.find(s => s.session_id === 'session-created-a')!
    assert.deepEqual(a.pending_candidates.map(c => c.value), ['flag{summary_a}'])
    const meta = summary.body.session_meta as Record<string, { created_at: number }>
    assert.equal(meta['session-created-a']?.created_at, 1_700_000_000_000)
    assert.equal(meta['session-created-b']?.created_at, 1_700_000_100_000)

    // /state and /observer both carry creation metadata so the panel can sort
    // buckets by creation time even before the summary poll arrives.
    const state = await invoke('GET', '/baton-layers/api/state?session=session-created-a', owner)
    assert.equal(((state.body.observer as { session_meta: Record<string, { created_at: number }> }).session_meta)['session-created-a']?.created_at, 1_700_000_000_000)
    const observer = await invoke('GET', '/baton-layers/api/observer', owner)
    assert.equal(((observer.body.session_meta as Record<string, { created_at: number }>)['session-created-b']?.created_at), 1_700_000_100_000)
  } finally {
    cleanup()
  }
})
