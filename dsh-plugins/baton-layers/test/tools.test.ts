import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  ToolManager,
  defaultToolLayer,
  executeLocalCliTool,
  parseCommandTemplate,
  parseToolLayerText,
  renderCommandTemplate,
  validateCliConfig,
  validateCustomToolInput,
} from '../src/tools.ts'

function localLayer() {
  return {
    settings: { disabled_builtins: [] as string[], disabled_mcp_tools: [] as string[] },
    cli_tools: {
      echoer: {
        title: 'Echo',
        description: 'Echo one argument',
        scope: 'local',
        path: '/bin/echo',
        args_template: '{msg}',
        timeout_secs: 5,
        requires_materials: false,
        use_sudo: false,
        enabled: true,
        tags: ['demo'],
      },
    },
  }
}

test('tools: template parsing and shell escaping', () => {
  assert.deepEqual(parseCommandTemplate('--file={filename} --out={out} --file={filename}'), [
    'filename',
    'out',
  ])
  assert.throws(() => parseCommandTemplate('{}'), /空占位符/)
  assert.throws(() => parseCommandTemplate('{a{b}'), /嵌套/)
  assert.throws(() => parseCommandTemplate('{a'), /未闭合/)
  assert.throws(() => parseCommandTemplate('{_tool}'), /_tool/)
  assert.throws(() => parseCommandTemplate('{a-b}'), /占位符非法/)
  assert.equal(renderCommandTemplate('{msg}', { msg: "a'b c" }), `'a'\\''b c'`)
  assert.throws(() => renderCommandTemplate('{msg}', { msg: '' }), /不能为空/)
  assert.throws(() => renderCommandTemplate('{msg}', {}), /缺少必填字段/)
  assert.equal(renderCommandTemplate('{msg}', { msg: 1 }), "'1'")
  assert.throws(() => renderCommandTemplate('{msg}', { msg: { nested: true } }), /必须是字符串/)
})

test('tools: config validation rejects remote/ssh and supports defaults', () => {
  const layer = localLayer()
  validateCliConfig('echoer', layer.cli_tools.echoer)
  assert.throws(
    () => validateCliConfig('remote1', { ...layer.cli_tools.echoer, scope: 'remote', ssh_host: 'box' }),
    /仅支持本地工具/,
  )
  assert.throws(() => validateCliConfig('BadUpper', layer.cli_tools.echoer), /工具名称非法/)
  assert.throws(() => validateCliConfig('shell', layer.cli_tools.echoer), /内置工具重名/)
  assert.throws(
    () => validateCliConfig('echoer', { ...layer.cli_tools.echoer, args_template: '{_tool}' }),
    /_tool/,
  )
})

test('tools: ToolManager catalog, disabled builtins, input validation and availability', () => {
  const layer = defaultToolLayer()
  layer.settings.disabled_builtins = ['search']
  layer.cli_tools.echoer = localLayer().cli_tools.echoer
  const manager = ToolManager.fromLayer(layer)
  const specs = manager.specs()
  assert.equal(specs.filter(spec => spec.source === 'builtin').length, 9)
  assert.equal(manager.findByName('search')?.enabled, false)
  assert.equal(manager.findByName('echoer')?.enabled, true)
  assert.equal(manager.findByName('echoer')?.fields[0], 'msg')
  assert.ok(manager.promptCatalog().includes('- echoer:'))
  assert.equal(manager.promptCatalog().includes('- search:'), false)
  assert.throws(() => manager.resolveTool('search'), /已禁用/)

  manager.validateNamedInput('echoer', { msg: 'hello' })
  assert.throws(() => manager.validateNamedInput('echoer', {}), /缺少必填字段/)
  assert.throws(() => manager.validateNamedInput('echoer', { msg: 'x', extra: 'y' }), /未知字段/)
  assert.throws(() => manager.validateNamedInput('echoer', { _tool: 'other', msg: 'x' }), /一致/)
  manager.validateNamedInput('text_analysis', { mode: 'lines' })
  assert.throws(() => manager.validateNamedInput('text_analysis', { mode: 'bad' }), /不支持/)
  manager.validateNamedInput('shell', { command: 'echo hi' })
  assert.throws(() => manager.validateNamedInput('shell', { command: '' }), /缺少命令/)

  const spec = manager.resolveTool('echoer')
  assert.equal(manager.renderCommand(spec, { msg: "a'b" }), `'/bin/echo' 'a'\\''b'`)

  const views = manager.statusViews({ fingerprint: false })
  const fp = views.find(view => view.name === 'fingerprint')
  assert.equal(fp?.available, false)
  assert.equal(fp?.unavailable_reason, '依赖模块未配置')
  const echoView = views.find(view => view.name === 'echoer')
  assert.equal(echoView?.available, true)
  assert.equal(echoView?.source, 'cli')
  assert.equal(echoView?.scope, 'local')
  assert.equal(echoView?.call_via, 'baton_tool_run')
  assert.equal(echoView?.material_upload_required, false)
  assert.equal(fp?.call_via, 'native')
})

test('tools: parseToolLayerText handles file and warnings', () => {
  const parsed = parseToolLayerText(`
[settings]
disabled_builtins = ["search"]
[cli_tools.echoer]
title = "Echo"
description = "Echo"
path = "/bin/echo"
args_template = "{msg}"
`)
  assert.equal(parsed.layer.cli_tools.echoer?.timeout_secs, 60)
  assert.equal(parsed.warnings.length, 0)
})

test('tools: execute local CLI with clean env, output capture and non-zero exit', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-layers-tools-'))
  try {
    const layer = defaultToolLayer()
    layer.cli_tools.echoer = localLayer().cli_tools.echoer
    layer.cli_tools.failer = {
      ...localLayer().cli_tools.echoer,
      title: 'Failer',
      description: 'Fail with exit 3',
      path: '/bin/sh',
      args_template: "-c 'exit 3'",
    }
    layer.cli_tools.envcheck = {
      ...localLayer().cli_tools.echoer,
      title: 'Env check',
      description: 'Print environment',
      path: '/usr/bin/env',
      args_template: '',
    }
    const manager = ToolManager.fromLayer(layer)
    const echo = await executeLocalCliTool(manager, 'echoer', { msg: "hello 'world'" }, { cwd: dir })
    assert.equal(echo.ok, true)
    assert.equal(echo.exit_code, 0)
    assert.equal(echo.stdout, "hello 'world'\n")
    assert.equal(echo.stderr, '')
    assert.equal(echo.truncated, false)
    // Numeric/boolean parameters are stringified (e.g. strings min_len=5).
    const numeric = await executeLocalCliTool(manager, 'echoer', { msg: 5 }, { cwd: dir })
    assert.equal(numeric.ok, true)
    assert.equal(numeric.stdout, '5\n')

    const failed = await executeLocalCliTool(manager, 'failer', {}, { cwd: dir })
    assert.equal(failed.ok, false)
    assert.equal(failed.exit_code, 3)
    assert.ok(failed.error?.includes('退出码 3'))
    assert.ok(failed.hints?.some(hint => hint.includes('退出码不等于')), 'non-zero exit should suggest checking partial output')

    process.env.BATON_TEST_SECRET = 'should-not-leak'
    try {
      const env = await executeLocalCliTool(manager, 'envcheck', {}, { cwd: dir })
      assert.equal(env.ok, true)
      assert.equal(env.stdout.includes('BATON_TEST_SECRET'), false)
      assert.ok(env.stdout.includes(`HOME=${dir}`))
      assert.ok(env.stdout.includes('LANG=C.UTF-8'))
      assert.ok(env.stdout.includes('TERM=xterm'))
    } finally {
      delete process.env.BATON_TEST_SECRET
    }

    const builtin = await executeLocalCliTool(manager, 'shell', { command: 'echo hi' }, { cwd: dir })
    assert.equal(builtin.ok, false)
    assert.ok(builtin.error?.includes('不是本地 CLI 工具'))

    const missing = await executeLocalCliTool(manager, 'nope', {}, { cwd: dir })
    assert.equal(missing.ok, false)
    assert.ok(missing.error?.includes('未找到工具'))

    // Truncation marker.
    const truncated = await executeLocalCliTool(
      manager,
      'echoer',
      { msg: 'x'.repeat(100) },
      { cwd: dir, outputLimitBytes: 10 },
    )
    assert.equal(truncated.ok, true)
    assert.equal(truncated.truncated, true)
    assert.ok(truncated.stdout.length <= 10)
    assert.ok(truncated.hints?.some(hint => hint.includes('被截断')), 'truncation should surface a hint')

    // Web scanners that return nothing get the soft-404 / binary-response reminder.
    layer.cli_tools.webscan = {
      ...localLayer().cli_tools.echoer,
      title: 'Web scan',
      description: 'Web scanner that prints nothing',
      path: '/bin/true',
      args_template: '',
      tags: ['web', 'scanner'],
    }
    const scanManager = ToolManager.fromLayer(layer)
    const scan = await executeLocalCliTool(scanManager, 'webscan', {}, { cwd: dir })
    assert.equal(scan.ok, true)
    assert.ok(scan.hints?.some(hint => hint.includes('软 404')))
    assert.ok(scan.hints?.some(hint => hint.includes('二进制')))

    // Invalid working directory resolves to a structured error (no rejection).
    const badCwd = await executeLocalCliTool(manager, 'echoer', { msg: 'x' }, {
      cwd: join(dir, 'missing-dir'),
    })
    assert.equal(badCwd.ok, false)
    assert.ok(badCwd.error?.includes('无法启动命令'))

    // Pre-aborted signal kills the process group quickly.
    layer.cli_tools.sleeper = {
      ...localLayer().cli_tools.echoer,
      title: 'Sleeper',
      description: 'Sleep',
      path: '/bin/sleep',
      args_template: '5',
      timeout_secs: 10,
    }
    const sleepManager = ToolManager.fromLayer(layer)
    const aborted = await executeLocalCliTool(sleepManager, 'sleeper', {}, {
      cwd: dir,
      signal: AbortSignal.abort(),
    })
    assert.equal(aborted.ok, false)
    assert.ok(aborted.duration_ms < 3000)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('tools: ida_headless accepts omitted target/format for non-target actions', () => {
  const layer = defaultToolLayer()
  layer.cli_tools.ida_headless = {
    title: 'IDA headless',
    description: 'IDA headless test double',
    scope: 'local',
    path: '/bin/echo',
    args_template: '{action} {filename} {target} --format {format}',
    prompt_usage: 'action=...; filename=绝对路径; target=可选',
    timeout_secs: 30,
    requires_materials: true,
    use_sudo: false,
    enabled: true,
    tags: ['ida'],
  }
  const manager = ToolManager.fromLayer(layer)
  const spec = manager.resolveTool('ida_headless')
  const schema = spec.input_schema as { required?: string[] }
  assert.deepEqual(schema.required, ['action', 'filename'])

  // No target and no format -> wrapper defaults (`-`, json).
  manager.validateNamedInput('ida_headless', { action: 'funcs', filename: '/tmp/a.ko' })
  assert.equal(
    manager.renderCommand(spec, { action: 'funcs', filename: '/tmp/a.ko' }),
    `'/bin/echo' 'funcs' '/tmp/a.ko' '-' --format 'json'`,
  )
  // info/strings/imports/exports also accept an omitted target.
  for (const action of ['info', 'funcs', 'strings', 'imports', 'exports']) {
    manager.validateNamedInput('ida_headless', { action, filename: '/tmp/a.ko' })
  }
  manager.validateNamedInput('ida_headless', { action: 'info', filename: '/tmp/a.ko', target: '-' })
  manager.validateNamedInput('ida_headless', { action: 'decompile', filename: '/tmp/a.ko', target: '0x401000' })
  assert.throws(
    () => manager.validateNamedInput('ida_headless', { action: 'decompile', filename: '/tmp/a.ko' }),
    /需要 input\.target/,
  )
  assert.throws(
    () => manager.validateNamedInput('ida_headless', { action: 'xrefs', filename: '/tmp/a.ko', target: '-' }),
    /需要 input\.target/,
  )
  assert.throws(
    () => manager.validateNamedInput('ida_headless', { action: 'bad', filename: '/tmp/a.ko' }),
    /不支持的 action/,
  )
  assert.throws(
    () => manager.validateNamedInput('ida_headless', { action: 'funcs', filename: '/tmp/a.ko', format: 'xml' }),
    /只支持 json 或 text/,
  )
})
