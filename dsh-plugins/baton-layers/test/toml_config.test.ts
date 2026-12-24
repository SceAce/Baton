import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { parseToml } from '../src/toml.ts'
import { loadAppConfig } from '../src/config.ts'
import { parseToolLayerText } from '../src/tools.ts'

test('toml: parses sections, arrays, inline tables, literals and comments', () => {
  const parsed = parseToml(`
# comment
title = "hello \\"world\\""
literal = 'C:\\tmp\\x'
multi = [
  "a",
  "b", # inline comment
]
flag = true
num = 42
float = 0.5

[a.b]
x = { k = 1, v = "z" }
[[list]]
name = "one"
[[list]]
name = "two"
`)
  assert.equal(parsed.title, 'hello "world"')
  assert.equal(parsed.literal, 'C:\\tmp\\x')
  assert.deepEqual(parsed.multi, ['a', 'b'])
  assert.equal(parsed.flag, true)
  assert.equal(parsed.num, 42)
  assert.equal(parsed.float, 0.5)
  assert.deepEqual((parsed.a as Record<string, unknown>).b, { x: { k: 1, v: 'z' } })
  assert.deepEqual(parsed.list, [{ name: 'one' }, { name: 'two' }])
})

test('config: loads Baton-shaped config under plugin config dir and resolves relative paths', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-config-'))
  try {
    mkdirSync(join(dir, 'data'), { recursive: true })
    writeFileSync(join(dir, 'data', 'knowledge.jsonl'), '{}\n')
    writeFileSync(
      join(dir, 'config.toml'),
      `
[fingerprint]
mode = "local"
min_score = 0.4
max_candidates = 5
fusion = true
kb_share_allowed = false
timeout_secs = 12

[dialogue]
timeout_secs = 9
base_url = "http://127.0.0.1:9999/v1"
small_model = "small"
reasoning_model = "reason"
`,
    )
    const loaded = loadAppConfig(dir)
    assert.equal(loaded.exists, true)
    assert.equal(loaded.config.fingerprint.mode, 'local')
    assert.equal(loaded.config.fingerprint.min_score, 0.4)
    assert.equal(loaded.config.fingerprint.max_candidates, 5)
    assert.equal(loaded.config.fingerprint.fusion, true)
    assert.equal(loaded.config.fingerprint.timeout_secs, 12)
    assert.equal(loaded.config.fingerprint.kb_path, join(dir, 'data', 'knowledge.jsonl'))
    assert.equal(loaded.config.fingerprint.base_dir, dir)
    assert.equal(loaded.config.dialogue.timeout_secs, 9)
    assert.equal(loaded.config.dialogue.base_url, 'http://127.0.0.1:9999/v1')
    assert.equal(loaded.config.dialogue.small_model, 'small')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('config: parses providers/models/pools/roles and rejects invalid provider url', () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-catalog-'))
  try {
    writeFileSync(
      join(dir, 'config.toml'),
      `
[providers.local]
kind = "openai_compatible"
base_url = "http://127.0.0.1:8080/v1"
timeout_secs = 30

[models.a]
provider = "local"
model = "model-a"
temperature = 0.2

[models.b]
provider = "local"
model = "model-b"

[pools.main]
members = ["a", "b"]

[roles]
dialogue_organizer = "a"
dialogue_reasoning = "main"
embedding = "b"
`,
    )
    const loaded = loadAppConfig(dir)
    assert.equal(loaded.config.providers.local?.base_url, 'http://127.0.0.1:8080/v1')
    assert.equal(loaded.config.models.a?.temperature, 0.2)
    assert.deepEqual(loaded.config.pools.main?.members, ['a', 'b'])
    assert.equal(loaded.config.roles.dialogue_reasoning, 'main')

    writeFileSync(
      join(dir, 'config.toml'),
      `[providers.bad]\nbase_url = "file:///etc/passwd"\n`,
    )
    assert.throws(() => loadAppConfig(dir), /http\/https/)

    writeFileSync(join(dir, 'config.toml'), `[fingerprint]\nmode = "embeddingg"\n`)
    assert.throws(() => loadAppConfig(dir), /fingerprint\.mode 非法/)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('tools config: parses local CLI tools, ignores remote/MCP with warnings, skips invalid', () => {
  const parsed = parseToolLayerText(`
[settings]
disabled_builtins = ["search"]

[cli_tools.echoer]
title = "Echo"
description = "Echo input"
scope = "local"
path = "/bin/echo"
args_template = "{msg}"
timeout_secs = 5
enabled = true

[cli_tools.remote_bad]
title = "Remote"
description = "Remote tool"
scope = "remote"
path = "/usr/bin/nmap"
args_template = "{target}"
ssh_host = "box"

[cli_tools.bad_tpl]
title = "Bad"
description = "Bad template"
path = "/bin/echo"
args_template = "{}"

[mcp_servers.fs]
transport = "stdio"
`)
  assert.deepEqual(parsed.layer.settings.disabled_builtins, ['search'])
  assert.ok(parsed.layer.cli_tools.echoer)
  assert.equal(parsed.layer.cli_tools.echoer?.args_template, '{msg}')
  assert.equal(parsed.layer.cli_tools.remote_bad, undefined)
  assert.equal(parsed.layer.cli_tools.bad_tpl, undefined)
  assert.ok(parsed.warnings.some(w => w.includes('remote_bad')))
  assert.ok(parsed.warnings.some(w => w.includes('bad_tpl')))
  assert.ok(parsed.warnings.some(w => w.includes('mcp_servers')))
})
