import test from 'node:test'
import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  defaultEmbeddingServiceConfig,
  normalizeEmbeddingServiceConfig,
  shouldAutoStart,
  EmbeddingServiceSupervisor,
  type EmbeddingServiceConfig,
} from '../src/service.ts'
import { GUIDANCE_NAME, GUIDANCE_ORDER, guidanceText, registerGuidance } from '../src/guidance.ts'
import { loadAppConfig } from '../src/config.ts'

function fakeChild(): { child: any; kills: string[] } {
  const emitter = new EventEmitter() as any
  emitter.pid = 4242
  emitter.exitCode = null
  emitter.killed = false
  emitter.spawnargs = ['python', 'serve_embeddings.py']
  const kills: string[] = []
  emitter.kill = (signal: string) => { kills.push(signal); return true }
  emitter.stdout = new EventEmitter()
  emitter.stderr = new EventEmitter()
  return { child: emitter, kills }
}

function configFor(overrides: Partial<EmbeddingServiceConfig> = {}): EmbeddingServiceConfig {
  return normalizeEmbeddingServiceConfig({
    ...defaultEmbeddingServiceConfig(),
    script_path: '/tmp/does-not-matter/serve_embeddings.py',
    python_path: '/tmp/does-not-matter/python',
    ...overrides,
  })
}

test('service: only loopback hosts, valid port and bounded timeout are accepted', () => {
  assert.throws(() => normalizeEmbeddingServiceConfig({ host: '0.0.0.0' }), /loopback/)
  assert.throws(() => normalizeEmbeddingServiceConfig({ host: '192.168.1.2' }), /loopback/)
  assert.throws(() => normalizeEmbeddingServiceConfig({ port: 0 }), /1\.\.65535/)
  assert.throws(() => normalizeEmbeddingServiceConfig({ port: 70000 }), /1\.\.65535/)
  assert.throws(() => normalizeEmbeddingServiceConfig({ start_timeout_secs: 0 }), /1\.\.600/)
  const ok = normalizeEmbeddingServiceConfig({ host: '::1', port: 9000 })
  assert.equal(ok.host, '::1')
  assert.equal(ok.port, 9000)
})

test('service: baseUrl brackets IPv6 and keeps loopback IPv4', () => {
  const supervisor = new EmbeddingServiceSupervisor()
  assert.equal(supervisor.baseUrl(configFor({ host: '127.0.0.1', port: 8090 })), 'http://127.0.0.1:8090')
  assert.equal(supervisor.baseUrl(configFor({ host: '::1', port: 8090 })), 'http://[::1]:8090')
})

test('service: start refuses a missing script or interpreter before spawning', async () => {
  let spawned = 0
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => { spawned += 1; throw new Error('should not spawn') }) as any,
  })
  await assert.rejects(() => supervisor.start(configFor()), /未找到 serve_embeddings\.py/)
  await assert.rejects(
    () => supervisor.start(configFor({ script_path: new URL(import.meta.url).pathname })),
    /未找到 Python 解释器/,
  )
  assert.equal(spawned, 0)
})

test('service: an external listener on the port is not adopted', async () => {
  const script = new URL(import.meta.url).pathname
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('{"ok":true}', { status: 200 }),
    spawn: (() => { throw new Error('must not spawn') }) as any,
  })
  await assert.rejects(
    () => supervisor.start(configFor({ script_path: script, python_path: script })),
    /已有服务响应/,
  )
})

test('service: start waits for health and stop only signals the managed child', async () => {
  const script = new URL(import.meta.url).pathname
  let healthy = false
  const { child, kills } = fakeChild()
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => child) as any,
  })
  const startPromise = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 5 }))
  setTimeout(() => { healthy = true }, 300)
  await startPromise
  const status = supervisor.status(configFor({ script_path: script, python_path: script }), true)
  assert.equal(status.state, 'running')
  assert.equal(status.managed, true)
  assert.equal(status.pid, 4242)

  const exitPromise = supervisor.stop()
  child.exitCode = 0
  child.emit('exit', 0, null)
  assert.equal(await exitPromise, true)
  assert.ok(kills.includes('SIGTERM'))
  assert.equal(supervisor.status(configFor(), false).managed, false)
})

test('service: stop is a no-op when this supervisor started nothing', async () => {
  const supervisor = new EmbeddingServiceSupervisor()
  assert.equal(await supervisor.stop(), false)
})

test('guidance: text carries routing rules and honors the enable switch', () => {
  const text = guidanceText({ enabled: true })
  assert.ok(text.includes('baton_fingerprint_match'))
  assert.ok(text.includes('baton_dialogue_ask'))
  assert.ok(text.includes('baton_search'))
  assert.ok(text.includes('baton_tool_run'))
  assert.ok(text.includes('baton_kb_resolve_reference'))
  assert.ok(text.includes('baton_fingerprint_peek'))
  assert.ok(text.includes('no_match'))
  assert.ok(text.includes('quotes'))
  assert.ok(text.includes('web_search'))
  // IDA GUI MCP needs a running IDA; the headless idalib tool is the fallback route.
  assert.ok(text.includes('ida_headless'))
  assert.ok(text.includes('mcp__ida-pro-mcp__*'))
  assert.ok(text.includes('absolute paths'))
  assert.ok(text.includes('Concrete trigger'))
  // False-negative trap protocol: one empty/non-zero/filtered result is not absence.
  assert.ok(text.includes('False-negative traps'))
  assert.ok(text.includes('soft 404'))
  assert.ok(text.includes('binary responses'))
  assert.ok(text.includes('partial stdout') || text.includes('Partial stdout'))
  assert.ok(text.includes('exit_code') && text.includes('truncated'))
  // The fingerprint layer is a standing, whole-solve capability, not one-shot intake.
  assert.ok(/standing capability|not a one-shot/i.test(text))
  assert.ok(text.includes('whole solve') || text.includes('stay available'))
  // Free-form evidence mid-analysis is an explicit input.
  assert.ok(text.includes('`text`'))
  assert.ok(/disassembled function name|magic string|error message/i.test(text))
  assert.ok(/stuck|hypothesis/i.test(text))
  assert.equal(guidanceText({ enabled: false }), '')
  const extra = guidanceText({ enabled: true, extra: '项目内优先使用 angr MCP。' })
  assert.ok(extra.includes('项目内优先使用 angr MCP。'))
})

test('guidance: registration uses a stable name/order and evaluates live config', () => {
  const calls: any[] = []
  const disposer = () => {}
  const fake = {
    section(section: any) { calls.push(section); return disposer },
  }
  let enabled = true
  const registered = registerGuidance(fake, () => ({ enabled }))
  assert.equal(registered, disposer)
  assert.equal(calls.length, 1)
  assert.equal(calls[0].name, GUIDANCE_NAME)
  assert.equal(calls[0].order, GUIDANCE_ORDER)
  assert.equal(calls[0].interpolate, false)
  assert.ok(String(calls[0].text({})).includes('baton_fingerprint_match'))
  enabled = false
  assert.equal(calls[0].text({}), '')
  assert.equal(registerGuidance(undefined, () => ({ enabled: true })), undefined)
})

test('config: parses [embedding_service] and [guidance] with defaults', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-svc-config-'))
  try {
    writeFileSync(join(dir, 'config.toml'), `
[fingerprint]
mode = "local"

[embedding_service]
host = "127.0.0.1"
port = 8091
auto_start = false
python_path = "./venv/bin/python"
script_path = "./serve.py"
extra_args = ["--device", "cpu"]
start_timeout_secs = 90

[guidance]
enabled = false
extra = "额外规则"
`)
    const loaded = loadAppConfig(dir)
    assert.equal(loaded.config.embedding_service.port, 8091)
    assert.equal(loaded.config.embedding_service.host, '127.0.0.1')
    assert.equal(loaded.config.embedding_service.start_timeout_secs, 90)
    assert.equal(loaded.config.embedding_service.auto_start, false)
    assert.deepEqual(loaded.config.embedding_service.extra_args, ['--device', 'cpu'])
    assert.equal(loaded.config.embedding_service.script_path, join(dir, 'serve.py'))
    assert.equal(loaded.config.guidance.enabled, false)
    assert.equal(loaded.config.guidance.extra, '额外规则')

    mkdirSync(join(dir, 'empty'), { recursive: true })
    const defaults = loadAppConfig(join(dir, 'empty'))
    assert.equal(defaults.config.embedding_service.port, 8090)
    assert.equal(defaults.config.embedding_service.host, '127.0.0.1')
    assert.equal(defaults.config.embedding_service.auto_start, true)
    assert.equal(defaults.config.guidance.enabled, true)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('config: rejects a non-loopback embedding_service host', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-svc-bad-'))
  try {
    writeFileSync(join(dir, 'config.toml'), `
[embedding_service]
host = "0.0.0.0"
`)
    assert.throws(() => loadAppConfig(dir), /loopback/)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('service: a start timeout kills the child and keeps the error reason', async () => {
  const script = new URL(import.meta.url).pathname
  const { child } = fakeChild()
  child.kill = () => { child.exitCode = 0; child.emit('exit', 0, 'SIGTERM'); return true }
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => child) as any,
  })
  await assert.rejects(
    () => supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 1 })),
    /未通过 \/health/,
  )
  const status = supervisor.status(configFor({ script_path: script, python_path: script }), false)
  assert.equal(status.state, 'error')
  assert.ok((status.error ?? '').includes('未通过'))
})

test('service: a requested stop ends in stopped even when the exit signal is not code 0', async () => {
  const script = new URL(import.meta.url).pathname
  let healthy = false
  const { child } = fakeChild()
  child.kill = () => { child.exitCode = null; child.emit('exit', null, 'SIGTERM'); return true }
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => child) as any,
  })
  const starting = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 5 }))
  setTimeout(() => { healthy = true }, 250)
  await starting
  const stopped = supervisor.stop()
  await new Promise(resolve => setTimeout(resolve, 40))
  assert.equal(await stopped, true)
  assert.equal(supervisor.status(configFor(), false).state, 'stopped')
  assert.equal(supervisor.status(configFor(), false).error, undefined)
})

test('service: two concurrent start() calls spawn only one child', async () => {
  const script = new URL(import.meta.url).pathname
  let spawns = 0
  let healthy = false
  const { child } = fakeChild()
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => { spawns += 1; return child }) as any,
  })
  const cfg = configFor({ script_path: script, python_path: script, start_timeout_secs: 5 })
  const first = supervisor.start(cfg)
  // Attach the rejection handler immediately: the second call rejects before
  // the first start finishes waiting for /health.
  const second = supervisor.start(cfg).then(() => 'resolved', (error: Error) => error.message)
  setTimeout(() => { healthy = true }, 300)
  await first
  assert.match(String(await second), /正在启动中/)
  assert.equal(spawns, 1)
})

test('service: status reports the endpoint the child bound, not a later-edited config', async () => {
  const script = new URL(import.meta.url).pathname
  let healthy = false
  const { child } = fakeChild()
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => child) as any,
  })
  const started = configFor({ script_path: script, python_path: script, port: 8090, start_timeout_secs: 5 })
  const pending = supervisor.start(started)
  setTimeout(() => { healthy = true }, 300)
  await pending
  const edited = configFor({ script_path: script, python_path: script, port: 9999 })
  const status = supervisor.status(edited, true)
  assert.equal(status.port, 8090)
  assert.equal(status.base_url, 'http://127.0.0.1:8090')
})

test('service: dispose during start reaps the child and leaves no rejection', async () => {
  const script = new URL(import.meta.url).pathname
  const { child } = fakeChild()
  child.kill = () => { child.exitCode = 0; child.emit('exit', 0, 'SIGTERM'); return true }
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => child) as any,
  })
  const pending = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 5 }))
  await new Promise(resolve => setTimeout(resolve, 60))
  let unhandled = 0
  const onUnhandled = (): void => { unhandled += 1 }
  process.on('unhandledRejection', onUnhandled)
  supervisor.dispose()
  await assert.rejects(pending, /插件已卸载/)
  await new Promise(resolve => setTimeout(resolve, 60))
  process.off('unhandledRejection', onUnhandled)
  assert.equal(unhandled, 0)
  const status = supervisor.status(configFor({ script_path: script, python_path: script }), false)
  assert.equal(status.managed, false)
  assert.equal(status.state, 'stopped')
})

test('service: a child that exits before /health fails fast with its output', async () => {
  const script = new URL(import.meta.url).pathname
  const { child } = fakeChild()
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => child) as any,
  })
  const started = Date.now()
  const pending = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 30 }))
  setTimeout(() => {
    child.exitCode = 0
    child.emit('exit', 0, null)
  }, 80)
  await assert.rejects(pending, /嵌入服务进程/)
  assert.ok(Date.now() - started < 3000, 'must not wait for the full start timeout')
})

test('service: a late exit from a timed-out child cannot clear a newer child', async () => {
  const script = new URL(import.meta.url).pathname
  const oldChild = fakeChild().child
  oldChild.kill = () => true // signals accepted, but exit never arrives
  let spawned = 0
  let healthy = false
  const newChild = fakeChild().child
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => { spawned += 1; return spawned === 1 ? oldChild : newChild as any }) as any,
  })
  // Force the old child to look dead so stopInternal's 12s wait is skipped.
  oldChild.exitCode = null
  const first = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 1 }))
  await assert.rejects(first, /未通过 \/health/)
  // Replaced child starts and becomes healthy.
  const second = supervisor.start(configFor({ script_path: script, python_path: script, start_timeout_secs: 5 }))
  setTimeout(() => { healthy = true }, 300)
  await second
  // The timed-out child finally exits: the newer child must stay managed.
  oldChild.exitCode = 0
  oldChild.emit('exit', 0, null)
  const status = supervisor.status(configFor({ script_path: script, python_path: script }), true)
  assert.equal(status.managed, true)
  assert.equal(status.pid, newChild.pid)
})

test('service: auto_start defaults on and auto-start is gated to local_model + matching loopback endpoint', () => {
  const defaults = defaultEmbeddingServiceConfig()
  assert.equal(defaults.auto_start, true)
  assert.equal(normalizeEmbeddingServiceConfig({ auto_start: false }).auto_start, false)
  const service = configFor({ auto_start: true, host: '127.0.0.1', port: 8090 })
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://127.0.0.1:8090/v1' }, service), true)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://localhost:8090/v1' }, service), true)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://[::1]:8090/v1' }, service), false, 'host must match the configured bind host')
  assert.equal(shouldAutoStart({ mode: 'local', base_url: 'http://127.0.0.1:8090/v1' }, service), false)
  assert.equal(shouldAutoStart({ mode: 'embedding', base_url: 'http://127.0.0.1:8090/v1' }, service), false)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://127.0.0.1:9999/v1' }, service), false)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'https://emb.example.com/v1' }, service), false)
  assert.equal(shouldAutoStart({ mode: 'local_model' }, service), false)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://127.0.0.1:8090/v1' }, configFor({ auto_start: false })), false)
  assert.equal(shouldAutoStart({ mode: 'local_model', base_url: 'http://127.0.0.1:8090/v1' }, configFor({ enabled: false })), false)
})

test('service: ensureStarted is a no-op when healthy, disabled, or already running', async () => {
  let spawned = 0
  const healthy = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 200 }),
    spawn: (() => { spawned += 1; throw new Error('must not spawn') }) as any,
  })
  assert.deepEqual(await healthy.ensureStarted(configFor()), { result: 'healthy' })
  assert.equal(spawned, 0)

  const disabled = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => { spawned += 1; throw new Error('must not spawn') }) as any,
  })
  assert.deepEqual(await disabled.ensureStarted(configFor({ enabled: false })), { result: 'skipped' })
  assert.deepEqual(await disabled.ensureStarted(configFor({ auto_start: false })), { result: 'skipped' })
  assert.equal(spawned, 0)
})

test('service: ensureStarted records a missing-script failure instead of throwing', async () => {
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: 503 }),
    spawn: (() => { throw new Error('must not spawn') }) as any,
  })
  const outcome = await supervisor.ensureStarted(configFor({ script_path: '/tmp/definitely-missing/serve.py' }))
  assert.equal(outcome.result, 'failed')
  assert.match(outcome.error ?? '', /嵌入服务自动启动失败/)
  assert.match(supervisor.status(configFor(), false).error ?? '', /serve_embeddings\.py/)
})

test('service: ensureStarted spawns once and becomes running', async () => {
  const script = new URL(import.meta.url).pathname
  const { child } = fakeChild()
  let spawned = 0
  let healthy = false
  const supervisor = new EmbeddingServiceSupervisor({
    fetch: async () => new Response('', { status: healthy ? 200 : 503 }),
    spawn: (() => { spawned += 1; return child }) as any,
  })
  const pending = supervisor.ensureStarted(configFor({ script_path: script, python_path: script, start_timeout_secs: 5 }))
  setTimeout(() => { healthy = true }, 250)
  assert.deepEqual(await pending, { result: 'started' })
  assert.equal(spawned, 1)
  // A second ensureStarted while managed is healthy: no second spawn.
  assert.deepEqual(await supervisor.ensureStarted(configFor({ script_path: script, python_path: script })), { result: 'healthy' })
  assert.equal(spawned, 1)
  const exitPromise = supervisor.stop()
  child.exitCode = 0
  child.emit('exit', 0, null)
  await exitPromise
})
