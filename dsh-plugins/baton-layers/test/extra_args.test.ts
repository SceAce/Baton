import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import {
  EXTRA_ARGS_TOOL_NAMES,
  ToolManager,
  defaultToolLayer,
  executeLocalCliTool,
  extraArgsProfileFor,
  validateCustomToolInput,
} from '../src/tools.ts'

function tool(overrides: Record<string, unknown>) {
  return {
    title: 'Demo',
    description: 'Demo tool',
    scope: 'local',
    path: '/bin/echo',
    args_template: '{msg}',
    timeout_secs: 5,
    requires_materials: false,
    use_sudo: false,
    enabled: true,
    tags: [] as string[],
    ...overrides,
  }
}

function webLayer() {
  const layer = defaultToolLayer()
  layer.cli_tools.ffuf = tool({
    title: 'ffuf',
    description: 'ffuf',
    args_template: '-w {wordlist} -u {url}',
    tags: ['web', 'scanner'],
  })
  layer.cli_tools.gobuster = tool({
    title: 'gobuster',
    description: 'gobuster',
    args_template: 'dir -u {url} -w {wordlist}',
    tags: ['web', 'scanner'],
  })
  layer.cli_tools.dirsearch = tool({
    title: 'dirsearch',
    description: 'dirsearch',
    args_template: '-u {url} -w {wordlist}',
    tags: ['web', 'scanner'],
  })
  layer.cli_tools.feroxbuster = tool({
    title: 'feroxbuster',
    description: 'feroxbuster',
    args_template: '-u {url} -w {wordlist}',
    tags: ['web', 'scanner'],
  })
  layer.cli_tools.echoer = tool({ title: 'Echo', args_template: '{msg}' })
  layer.cli_tools.pcap_triage = tool({
    title: 'pcap',
    description: 'pcap',
    path: '/bin/true',
    args_template: '--file {filename} --mode {mode}',
    tags: ['forensics', 'pcap', 'readonly'],
  })
  return layer
}

const FFUF_INPUT = { url: 'http://target/FUZZ', wordlist: '/tmp/words.txt' }
const GOBUSTER_INPUT = { url: 'http://target/', wordlist: '/tmp/words.txt' }
const DIRSEARCH_INPUT = { url: 'http://target/', wordlist: '/tmp/words.txt' }
const FEROX_INPUT = { url: 'http://target/', wordlist: '/tmp/words.txt' }

test('extra_args: only Web fuzz tools expose the optional schema field', () => {
  const manager = ToolManager.fromLayer(webLayer())
  assert.deepEqual([...EXTRA_ARGS_TOOL_NAMES].sort(), ['dirsearch', 'feroxbuster', 'ffuf', 'gobuster'])
  for (const name of ['ffuf', 'gobuster', 'dirsearch', 'feroxbuster']) {
    const spec = manager.resolveTool(name)
    const props = spec.input_schema.properties as Record<string, Record<string, unknown>>
    assert.ok(props.extra_args, `${name} schema must include extra_args`)
    assert.equal(props.extra_args.type, 'array')
    assert.equal((props.extra_args.items as Record<string, unknown>).type, 'string')
    assert.equal(spec.input_schema.required?.includes('extra_args'), false)
    // Template fields stay required and unchanged.
    assert.ok(spec.input_schema.required?.includes('url'))
  }
  const echoProps = manager.resolveTool('echoer').input_schema.properties as Record<string, unknown>
  assert.equal(echoProps.extra_args, undefined)
  const pcapProps = manager.resolveTool('pcap_triage').input_schema.properties as Record<string, unknown>
  assert.equal(pcapProps.extra_args, undefined)
  // Executable basename also resolves the profile (e.g. renamed wrapper -> /usr/bin/ffuf).
  assert.equal(extraArgsProfileFor('my-fuzzer', '/usr/bin/ffuf')?.tool, 'ffuf')
  assert.equal(extraArgsProfileFor('pcap_triage', '/repo/scripts/tools/pcap_triage.py'), undefined)
})

test('extra_args: allowlisted flags/values are accepted for all four tools', () => {
  const manager = ToolManager.fromLayer(webLayer())
  // ffuf: -ac, -e, -fs/-fl/-fw, -fc; status/size ranges and lists.
  manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: ['-ac', '-e', '.zip,.bak'] })
  manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: ['-fs', '28', '-fl', '10-20', '-fw', '1,2', '-fc', '403,404'] })
  manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: [] })
  manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: null })
  // gobuster: --exclude-length/--xl, -x/--extensions, --force, and --flag=value form.
  manager.validateNamedInput('gobuster', { ...GOBUSTER_INPUT, extra_args: ['--exclude-length', '28', '-x', 'zip,bak', '--force'] })
  manager.validateNamedInput('gobuster', { ...GOBUSTER_INPUT, extra_args: ['--exclude-length=28', '--extensions=.zip,.bak', '--xl=203-206'] })
  // dirsearch: -e/--extensions, -f/--force-extensions, --exclude-status/-x.
  manager.validateNamedInput('dirsearch', { ...DIRSEARCH_INPUT, extra_args: ['-e', 'zip,bak', '-f', '--exclude-status', '301,500-599'] })
  manager.validateNamedInput('dirsearch', { ...DIRSEARCH_INPUT, extra_args: ['--extensions=.zip', '--force-extensions', '-x', '404'] })
  // feroxbuster: -x/--extensions, -B/--collect-backups (boolean or optional value), -C/--filter-status.
  manager.validateNamedInput('feroxbuster', { ...FEROX_INPUT, extra_args: ['-x', 'zip,bak', '--collect-backups', '-C', '200'] })
  manager.validateNamedInput('feroxbuster', { ...FEROX_INPUT, extra_args: ['-x', 'php', '-x', 'js', '-B', 'zip,bak', '--filter-status=401,403'] })
  manager.validateNamedInput('feroxbuster', { ...FEROX_INPUT, extra_args: ['--collect-backups=.zip,.bak'] })
})

test('extra_args: rendered after the template and POSIX shell-quoted', () => {
  const manager = ToolManager.fromLayer(webLayer())
  assert.equal(
    manager.renderCommand(manager.resolveTool('ffuf'), {
      ...FFUF_INPUT,
      extra_args: ['-ac', '-e', '.zip,.bak'],
    }),
    `'/bin/echo' -w '/tmp/words.txt' -u 'http://target/FUZZ' '-ac' '-e' '.zip,.bak'`,
  )
  assert.equal(
    manager.renderCommand(manager.resolveTool('gobuster'), {
      ...GOBUSTER_INPUT,
      extra_args: ['--exclude-length', '28', '-x', 'zip,bak'],
    }),
    `'/bin/echo' dir -u 'http://target/' -w '/tmp/words.txt' '--exclude-length' '28' '-x' 'zip,bak'`,
  )
  // Without extra_args the rendered command is unchanged.
  assert.equal(
    manager.renderCommand(manager.resolveTool('ffuf'), FFUF_INPUT),
    `'/bin/echo' -w '/tmp/words.txt' -u 'http://target/FUZZ'`,
  )
  // Inline --flag=value is preserved as a single shell-safe token.
  assert.equal(
    manager.renderCommand(manager.resolveTool('gobuster'), {
      ...GOBUSTER_INPUT,
      extra_args: ['--exclude-length=28'],
    }),
    `'/bin/echo' dir -u 'http://target/' -w '/tmp/words.txt' '--exclude-length=28'`,
  )
})

test('extra_args: unknown flags, bare values and missing values are rejected clearly', () => {
  const manager = ToolManager.fromLayer(webLayer())
  const ffuf = manager.resolveTool('ffuf')
  // ffuf -x is a proxy flag, not an extension flag, and must not be allowlisted.
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-x', 'http://127.0.0.1:8080'] }),
    /不支持 flag "-x"/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['--exclude-length', '28'] }),
    /不支持 flag "--exclude-length"/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-H', 'X:y'] }),
    /不支持 flag "-H"/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['.zip'] }),
    /孤立的位置参数/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-e'] }),
    /-e 需要一个值/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-e', '-ac'] }),
    /-e 需要一个值/,
  )
  assert.throws(
    () => validateCustomToolInput(manager.resolveTool('gobuster'), {
      ...GOBUSTER_INPUT,
      extra_args: ['-C', '200'],
    }),
    /不支持 flag "-C"/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-fs', 'abc'] }),
    /值格式非法/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-fc', '99'] }),
    /值格式非法/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-e', '.zip!'] }),
    /值格式非法/,
  )
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra_args: ['-ac', '-e'] }),
    /-e 需要一个值/,
  )
  // Unknown fields are still rejected as before.
  assert.throws(
    () => validateCustomToolInput(ffuf, { ...FFUF_INPUT, extra: 'y' }),
    /未知字段/,
  )
})

test('extra_args: shell injection payloads are rejected before rendering', () => {
  const manager = ToolManager.fromLayer(webLayer())
  const badValues = [
    'zip;id',
    'zip bak',
    '$(id)',
    '`id`',
    'zip|cat',
    'zip>out',
    'zip<in',
    'zip&&id',
    "zip'x",
    'zip"x',
    'zip\n.bak',
    'zip\r\n.bak',
    'zip\\x',
    'zip(1)',
  ]
  for (const value of badValues) {
    assert.throws(
      () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: ['-e', value] }),
      /不允许的字符/,
      `value ${JSON.stringify(value)} must be rejected`,
    )
    assert.throws(
      () => manager.renderCommand(manager.resolveTool('ffuf'), { ...FFUF_INPUT, extra_args: ['-e', value] }),
      /不允许的字符/,
      `render for ${JSON.stringify(value)} must be rejected`,
    )
  }
  // Shell metacharacters in a flag token are rejected too.
  for (const token of ['-ac;id', '-ac$(id)', '-e;id']) {
    assert.throws(
      () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: [token, '.zip'] }),
      /不允许的字符/,
    )
  }
  // No partially rendered command is ever produced for rejected input.
  assert.throws(
    () => manager.renderCommand(manager.resolveTool('gobuster'), {
      ...GOBUSTER_INPUT,
      extra_args: ['--exclude-length', '28; touch /tmp/pwned'],
    }),
    /不允许的字符/,
  )
})

test('extra_args: shape/count/length limits are enforced', () => {
  const manager = ToolManager.fromLayer(webLayer())
  assert.throws(
    () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: '-ac' }),
    /必须是字符串数组/,
  )
  assert.throws(
    () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: [1] }),
    /必须是字符串/,
  )
  assert.throws(
    () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: [''] }),
    /不能为空字符串/,
  )
  assert.throws(
    () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: ['-e', 'x'.repeat(129)] }),
    /过长/,
  )
  assert.throws(
    () => manager.validateNamedInput('ffuf', { ...FFUF_INPUT, extra_args: Array.from({ length: 25 }, () => '-ac') }),
    /最多允许 24 项/,
  )
  // 8 valid tokens of ~60 chars exceed the 400-char total budget.
  const longExt = 'a'.repeat(60)
  assert.throws(
    () => manager.validateNamedInput('ffuf', {
      ...FFUF_INPUT,
      extra_args: Array.from({ length: 8 }, () => ['-e', longExt]).flat(),
    }),
    /总长度过长/,
  )
})

test('extra_args: unsupported tools reject the field explicitly (validate + execute)', async () => {
  const manager = ToolManager.fromLayer(webLayer())
  for (const [name, input] of [
    ['echoer', { msg: 'hi', extra_args: ['-ac'] }],
    ['pcap_triage', { filename: '/tmp/a.pcap', mode: 'overview', extra_args: ['-ac'] }],
  ] as const) {
    assert.throws(
      () => manager.validateNamedInput(name, input),
      /不支持 extra_args/,
      `${name} must reject extra_args`,
    )
  }
  const echo = await executeLocalCliTool(manager, 'echoer', { msg: 'hi', extra_args: ['-ac'] }, { cwd: '/tmp' })
  assert.equal(echo.ok, false)
  assert.equal(echo.exit_code, null)
  assert.ok(echo.error?.includes('不支持 extra_args'))
  assert.equal(echo.stdout, '')
})

test('extra_args: execute passes allowlisted tokens as literal argv values', async () => {
  const manager = ToolManager.fromLayer(webLayer())
  const result = await executeLocalCliTool(
    manager,
    'ffuf',
    { ...FFUF_INPUT, extra_args: ['-ac', '-e', '.zip,.bak', '-fs', '28'] },
    { cwd: '/tmp' },
  )
  assert.equal(result.ok, true)
  assert.equal(result.exit_code, 0)
  assert.equal(result.stdout.trim(), '-w /tmp/words.txt -u http://target/FUZZ -ac -e .zip,.bak -fs 28')
  // The rendered command preserves quoting; no shell expansion happens on values.
  assert.ok(result.command.includes(`'-e' '.zip,.bak'`))
  assert.ok(result.command.includes(`'-fs' '28'`))
})

test('extra_args: catalog prompt_usage documents the allowlists and pcap_triage entry', () => {
  const catalogPath = fileURLToPath(new URL('../../../scripts/install/tools_catalog.json', import.meta.url))
  const catalog = JSON.parse(readFileSync(catalogPath, 'utf8')) as {
    tools: Record<string, { prompt_usage?: string; args_template?: string; script?: string; tags?: string[] }>
  }
  for (const name of ['ffuf', 'gobuster', 'dirsearch', 'feroxbuster']) {
    const usage = catalog.tools[name]?.prompt_usage ?? ''
    assert.ok(usage.includes('extra_args'), `${name} prompt_usage should mention extra_args`)
    assert.ok(usage.includes('bash'), `${name} prompt_usage should say non-allowlisted flags need bash`)
  }
  assert.ok(catalog.tools.ffuf?.prompt_usage?.includes('["-ac","-e",".zip,.bak"]'))
  assert.ok(catalog.tools.gobuster?.prompt_usage?.includes('["--exclude-length","28","-x","zip,bak"]'))
  assert.ok(catalog.tools.feroxbuster?.prompt_usage?.includes('["-x","zip,bak"]'))
  assert.ok(catalog.tools.dirsearch?.prompt_usage?.includes('["-e","zip,bak","-f"]'))
  const pcap = catalog.tools.pcap_triage
  assert.ok(pcap, 'catalog must define pcap_triage')
  assert.equal(pcap.script, 'scripts/tools/pcap_triage.py')
  assert.equal(pcap.args_template, '--file {filename} --mode {mode}')
  assert.deepEqual(pcap.tags, ['forensics', 'pcap', 'readonly'])
  assert.ok(pcap.prompt_usage?.includes('overview'))
  assert.ok(pcap.prompt_usage?.includes('不写盘'))
})
