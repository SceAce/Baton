import test, { after } from 'node:test'
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  copyFileSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  ToolManager,
  defaultToolLayer,
  executeLocalCliTool,
} from '../src/tools.ts'

const SCRIPT = fileURLToPath(new URL('../../../scripts/tools/pcap_triage.py', import.meta.url))
const CATALOG = fileURLToPath(new URL('../../../scripts/install/tools_catalog.json', import.meta.url))
const CONFIGURE_TOOLS = fileURLToPath(new URL('../../../scripts/install/configure_tools.py', import.meta.url))
const PYTHON = process.env.BATON_PCAP_PYTHON || process.env.PYTHON || 'python3'

// ---------------------------------------------------------------------------
// Minimal packet builders so the test never depends on scapy for classic pcap.
// ---------------------------------------------------------------------------

function u16(value: number): Buffer {
  const out = Buffer.alloc(2)
  out.writeUInt16BE(value, 0)
  return out
}

function u32(value: number): Buffer {
  const out = Buffer.alloc(4)
  out.writeUInt32BE(value, 0)
  return out
}

function ip4(address: string): Buffer {
  return Buffer.from(address.split('.').map(part => Number(part)))
}

function ethernet(ethertype: number, payload: Buffer): Buffer {
  const header = Buffer.alloc(14)
  Buffer.from([0x02, 0x00, 0x00, 0x00, 0x00, 0x02]).copy(header, 0)
  Buffer.from([0x02, 0x00, 0x00, 0x00, 0x00, 0x01]).copy(header, 6)
  header.writeUInt16BE(ethertype, 12)
  return Buffer.concat([header, payload])
}

function ipv4(src: string, dst: string, proto: number, payload: Buffer): Buffer {
  const header = Buffer.alloc(20)
  header[0] = 0x45
  header.writeUInt16BE(20 + payload.length, 2)
  header.writeUInt16BE(0x1234, 4)
  header.writeUInt16BE(0x4000, 6)
  header[8] = 64
  header[9] = proto
  ip4(src).copy(header, 12)
  ip4(dst).copy(header, 16)
  return Buffer.concat([header, payload])
}

function udp(sport: number, dport: number, payload: Buffer): Buffer {
  const header = Buffer.alloc(8)
  header.writeUInt16BE(sport, 0)
  header.writeUInt16BE(dport, 2)
  header.writeUInt16BE(8 + payload.length, 4)
  header.writeUInt16BE(0, 6)
  return Buffer.concat([header, payload])
}

function tcp(sport: number, dport: number, seq: number, ack: number, flags: number, payload: Buffer): Buffer {
  const header = Buffer.alloc(20)
  header.writeUInt16BE(sport, 0)
  header.writeUInt16BE(dport, 2)
  header.writeUInt32BE(seq, 4)
  header.writeUInt32BE(ack, 8)
  header[12] = 0x50
  header[13] = flags
  header.writeUInt16BE(0xffff, 14)
  return Buffer.concat([header, payload])
}

function dnsName(name: string): Buffer {
  const parts = name.split('.').filter(Boolean)
  const chunks: Buffer[] = []
  for (const part of parts) {
    const label = Buffer.from(part, 'ascii')
    chunks.push(Buffer.from([label.length]), label)
  }
  chunks.push(Buffer.from([0]))
  return Buffer.concat(chunks)
}

function dnsHeader(id: number, flags: number, qd: number, an: number): Buffer {
  const header = Buffer.alloc(12)
  header.writeUInt16BE(id, 0)
  header.writeUInt16BE(flags, 2)
  header.writeUInt16BE(qd, 4)
  header.writeUInt16BE(an, 6)
  return header
}

function dnsQuery(id: number, name: string): Buffer {
  return Buffer.concat([dnsHeader(id, 0x0100, 1, 0), dnsName(name), u16(1), u16(1)])
}

function dnsResponse(id: number, name: string, answerIp: string): Buffer {
  return Buffer.concat([
    dnsHeader(id, 0x8180, 1, 1),
    dnsName(name),
    u16(1),
    u16(1),
    Buffer.from([0xc0, 0x0c]), // compression pointer to question name
    u16(1),
    u16(1),
    u32(60),
    u16(4),
    ip4(answerIp),
  ])
}

interface PcapPacket {
  ts: number
  frame: Buffer
}

function buildPcap(packets: PcapPacket[]): Buffer {
  const global = Buffer.alloc(24)
  global.writeUInt32LE(0xa1b2c3d4, 0) // bytes d4 c3 b2 a1 -> little-endian microsecond magic
  global.writeUInt16LE(2, 4)
  global.writeUInt16LE(4, 6)
  global.writeUInt32LE(0, 8)
  global.writeUInt32LE(0, 12)
  global.writeUInt32LE(65535, 16)
  global.writeUInt32LE(1, 20) // LINKTYPE_ETHERNET
  const parts: Buffer[] = [global]
  for (const packet of packets) {
    const seconds = Math.floor(packet.ts)
    const micros = Math.round((packet.ts - seconds) * 1_000_000)
    const record = Buffer.alloc(16)
    record.writeUInt32LE(seconds, 0)
    record.writeUInt32LE(micros, 4)
    record.writeUInt32LE(packet.frame.length, 8)
    record.writeUInt32LE(packet.frame.length, 12)
    parts.push(record, packet.frame)
  }
  return Buffer.concat(parts)
}

function buildFixturePackets(): PcapPacket[] {
  const base = 1_700_000_000
  const dnsQueryPayload = dnsQuery(0x1234, 'example.test')
  const dnsResponsePayload = dnsResponse(0x1234, 'example.test', '10.1.2.3')
  const httpRequest = Buffer.from(
    'GET /index.html HTTP/1.1\r\nHost: example.test\r\nUser-Agent: baton-test\r\n\r\n',
    'ascii',
  )
  const httpResponse = Buffer.from(
    'HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nServer: test\r\n\r\nhello',
    'ascii',
  )
  const sip = Buffer.from(
    'INVITE sip:alice@example.test SIP/2.0\r\nVia: SIP/2.0/UDP 10.0.0.1:51000\r\n\r\n',
    'ascii',
  )
  return [
    {
      ts: base,
      frame: ethernet(0x0800, ipv4('10.0.0.1', '10.0.0.2', 17, udp(53000, 53, dnsQueryPayload))),
    },
    {
      ts: base + 0.01,
      frame: ethernet(0x0800, ipv4('10.0.0.2', '10.0.0.1', 17, udp(53, 53000, dnsResponsePayload))),
    },
    {
      ts: base + 0.02,
      frame: ethernet(0x0800, ipv4('10.0.0.1', '10.0.0.2', 6, tcp(40000, 80, 1, 0, 0x18, httpRequest))),
    },
    {
      ts: base + 0.03,
      frame: ethernet(0x0800, ipv4('10.0.0.2', '10.0.0.1', 6, tcp(80, 40000, 1, 2, 0x18, httpResponse))),
    },
    {
      ts: base + 0.04,
      frame: ethernet(
        0x0800,
        ipv4('10.0.0.1', '10.0.0.3', 17, udp(5000, 6000, Buffer.from('alpha-beta-string-here', 'ascii'))),
      ),
    },
    {
      ts: base + 0.05,
      frame: ethernet(0x0800, ipv4('10.0.0.1', '10.0.0.2', 17, udp(51000, 5060, sip))),
    },
  ]
}

const FIXTURE = (() => {
  const dir = mkdtempSync(join(tmpdir(), 'baton-pcap-triage-'))
  const pcapPath = join(dir, 'sample.pcap')
  writeFileSync(pcapPath, buildPcap(buildFixturePackets()))
  return { dir, pcapPath }
})()

after(() => {
  rmSync(FIXTURE.dir, { recursive: true, force: true })
})

interface RunResult {
  status: number | null
  stdout: string
  stderr: string
}

function runPcap(args: string[], options: { cwd?: string; pythonArgs?: string[] } = {}): RunResult {
  const result = spawnSync(PYTHON, [...(options.pythonArgs ?? []), SCRIPT, ...args], {
    cwd: options.cwd ?? FIXTURE.dir,
    encoding: 'utf8',
    timeout: 30_000,
  })
  return {
    status: result.status,
    stdout: result.stdout ?? '',
    stderr: result.stderr ?? '',
  }
}

function assertOk(result: RunResult, label: string): void {
  assert.equal(result.status, 0, `${label} should exit 0; stderr=${result.stderr}`)
  assert.equal(result.stderr, '', `${label} should not write stderr`)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

test('pcap_triage: overview reports file/packets/time/protocols/top conversations and DNS+HTTP summary', () => {
  const result = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'overview'])
  assertOk(result, 'overview')
  const out = result.stdout
  assert.match(out, /^pcap_triage mode=overview version=1\.0/m)
  assert.match(out, new RegExp(`file: ${FIXTURE.pcapPath.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')} \\(\\d+ bytes\\)`))
  assert.match(out, /format: pcap\n/)
  assert.match(out, /linktypes: 1 \(Ethernet\); pcap_version=2\.4; snaplen=65535/)
  assert.match(out, /packets: 6 processed; captured_bytes=\d+/)
  assert.match(out, /time_range: 2023-11-14T22:13:20\.000Z \.\. 2023-11-14T22:13:20\.050Z \(duration=0\.050s\)/)
  assert.match(out, /protocols:\n  udp: 4 packets, \d+ bytes \(66\.7%\)\n  tcp: 2 packets, \d+ bytes \(33\.3%\)/)
  assert.match(out, /top_conversations \(4 of 4\):/)
  assert.match(out, /tcp 10\.0\.0\.1:40000 <-> 10\.0\.0\.2:80 packets=2 bytes=\d+ duration=0\.010s/)
  assert.match(out, /udp 10\.0\.0\.1:53000 <-> 10\.0\.0\.2:53 packets=2 bytes=\d+/)
  assert.match(out, /dns_summary: queries=1 responses=1 rcodes=NOERROR:1; domains=example\.test\(1\)/)
  assert.match(out, /http_summary: requests=1 responses=1 statuses=200:1; hosts=example\.test\(1\)/)
  assert.match(out, /next_steps: conversations=/)
  // Default mode is overview.
  const defaultMode = runPcap(['--file', FIXTURE.pcapPath])
  assertOk(defaultMode, 'default overview')
  assert.equal(defaultMode.stdout, out)
})

test('pcap_triage: conversations lists all bidirectional conversations and honors --top', () => {
  const all = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'conversations'])
  assertOk(all, 'conversations')
  const out = all.stdout
  assert.match(out, /conversations \(4 of 4\):/)
  assert.match(out, /tcp 10\.0\.0\.1:40000 <-> 10\.0\.0\.2:80 packets=2 bytes=\d+/)
  assert.match(out, /udp 10\.0\.0\.1:53000 <-> 10\.0\.0\.2:53 packets=2 bytes=\d+/)
  assert.match(out, /udp 10\.0\.0\.1:51000 <-> 10\.0\.0\.2:5060 packets=1 bytes=\d+/)
  assert.match(out, /udp 10\.0\.0\.1:5000 <-> 10\.0\.0\.3:6000 packets=1 bytes=\d+/)

  const limited = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'conversations', '--top', '2'])
  assertOk(limited, 'conversations --top 2')
  assert.match(limited.stdout, /conversations \(2 of 4\):/)
  assert.equal(limited.stdout.includes('10.0.0.1:5000'), false)
})

test('pcap_triage: dns mode decodes questions, compressed answer names and A records', () => {
  const result = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'dns'])
  assertOk(result, 'dns')
  const out = result.stdout
  assert.match(out, /dns_summary: queries=1 responses=1 rcodes=NOERROR:1; domains=example\.test\(1\)/)
  assert.match(out, /dns_messages \(2 of 2; cap=200\):/)
  assert.match(out, /- 10\.0\.0\.1:53000 -> 10\.0\.0\.2:53 \[udp\] QUERY id=0x1234 A example\.test/)
  assert.match(
    out,
    /- 10\.0\.0\.2:53 -> 10\.0\.0\.1:53000 \[udp\] RESPONSE id=0x1234 NOERROR A example\.test answers: example\.test A 10\.1\.2\.3 ttl=60/,
  )
})

test('pcap_triage: http mode extracts request/response first lines, status and headers', () => {
  const result = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'http'])
  assertOk(result, 'http')
  const out = result.stdout
  assert.match(out, /http_summary: requests=1 responses=1 statuses=200:1; hosts=example\.test\(1\)/)
  assert.match(out, /http_messages \(2 of 2; cap=200\):/)
  assert.match(out, /- 10\.0\.0\.1:40000 -> 10\.0\.0\.2:80 REQUEST GET \/index\.html HTTP\/1\.1 host=example\.test/)
  assert.match(
    out,
    /- 10\.0\.0\.2:80 -> 10\.0\.0\.1:40000 RESPONSE HTTP\/1\.1 200 OK content_type=text\/plain content_length=5 server=test/,
  )
})

test('pcap_triage: streams mode shows directional payload previews without reassembly claims', () => {
  const result = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'streams', '--top', '10'])
  assertOk(result, 'streams')
  const out = result.stdout
  assert.match(out, /streams \(top 6 of 6 directional flows; payload preview capped, no full TCP reassembly\):/)
  assert.match(out, /tcp 10\.0\.0\.1:40000 -> 10\.0\.0\.2:80 packets=1 bytes=\d+ payload=72/)
  assert.match(out, /preview: GET \/index\.html HTTP\/1\.1  Host: example\.test/)
  assert.match(out, /udp 10\.0\.0\.1:51000 -> 10\.0\.0\.2:5060/)
  assert.match(out, /preview: INVITE sip:alice@example\.test SIP\/2\.0/)
})

test('pcap_triage: strings mode extracts printable ASCII (and de-duplicates)', () => {
  const result = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'strings'])
  assertOk(result, 'strings')
  const out = result.stdout
  assert.match(out, /strings \(unique=\d+, cap=200, truncated=false; ASCII>=4 \+ UTF-16LE\):/)
  assert.match(out, /alpha-beta-string-here/)
  assert.match(out, /GET \/index\.html HTTP\/1\.1/)
  assert.match(out, /INVITE sip:alice@example\.test SIP\/2\.0/)
  // No raw control characters from capture content may reach stdout.
  assert.equal(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/.test(out), false)
})

test('pcap_triage: input is read-only; relative paths and symlinks work from cwd', () => {
  const workDir = mkdtempSync(join(tmpdir(), 'baton-pcap-ro-'))
  try {
    const relPath = join(workDir, 'rel.pcap')
    copyFileSync(FIXTURE.pcapPath, relPath)
    const linkPath = join(workDir, 'link.pcap')
    symlinkSync('rel.pcap', linkPath)
    const beforeBytes = readFileSync(relPath)
    const beforeStat = statSync(relPath)
    const beforeList = readdirSync(workDir).sort()
    const rel = runPcap(['--file', 'rel.pcap', '--mode', 'overview'], { cwd: workDir })
    assertOk(rel, 'relative path')
    assert.match(rel.stdout, /packets: 6 processed/)
    const viaLink = runPcap(['--file', linkPath, '--mode', 'dns'], { cwd: workDir })
    assertOk(viaLink, 'symlink path')
    assert.match(viaLink.stdout, /QUERY id=0x1234 A example\.test/)
    // Input bytes, mtime/size and directory contents must be unchanged.
    assert.deepEqual(readFileSync(relPath), beforeBytes)
    const afterStat = statSync(relPath)
    assert.equal(afterStat.mtimeMs, beforeStat.mtimeMs)
    assert.equal(afterStat.size, beforeStat.size)
    assert.deepEqual(readdirSync(workDir).sort(), beforeList)
  } finally {
    rmSync(workDir, { recursive: true, force: true })
  }
})

test('pcap_triage: clear errors for missing/unsupported/truncated/special files and bad mode', () => {
  const workDir = mkdtempSync(join(tmpdir(), 'baton-pcap-err-'))
  try {
    const missing = runPcap(['--file', join(workDir, 'missing.pcap')])
    assert.equal(missing.status, 2)
    assert.equal(missing.stdout, '')
    assert.match(missing.stderr, /文件不存在/)

    const badPath = join(workDir, 'not-a.pcap')
    writeFileSync(badPath, 'this is not a pcap file')
    const unsupported = runPcap(['--file', badPath])
    assert.equal(unsupported.status, 2)
    assert.equal(unsupported.stdout, '')
    assert.match(unsupported.stderr, /不支持的文件格式（magic=0x/)
    assert.match(unsupported.stderr, /pcapng/)

    const emptyPath = join(workDir, 'empty.pcap')
    writeFileSync(emptyPath, '')
    const empty = runPcap(['--file', emptyPath])
    assert.equal(empty.status, 2)
    assert.match(empty.stderr, /文件为空/)

    const truncatedPath = join(workDir, 'truncated.pcap')
    const header = Buffer.alloc(24)
    header.writeUInt32LE(0xa1b2c3d4, 0)
    header.writeUInt16LE(2, 4)
    header.writeUInt16LE(4, 6)
    header.writeUInt32LE(65535, 16)
    header.writeUInt32LE(1, 20)
    const record = Buffer.alloc(16)
    record.writeUInt32LE(1, 0)
    record.writeUInt32LE(0, 4)
    record.writeUInt32LE(100, 8)
    record.writeUInt32LE(100, 12)
    writeFileSync(truncatedPath, Buffer.concat([header, record, Buffer.from('short')]))
    const truncated = runPcap(['--file', truncatedPath])
    assert.equal(truncated.status, 2)
    assert.equal(truncated.stdout, '')
    assert.match(truncated.stderr, /截断/)

    const directory = runPcap(['--file', workDir])
    assert.equal(directory.status, 2)
    assert.match(directory.stderr, /不是普通文件/)

    const badMode = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'bogus'])
    assert.equal(badMode.status, 2)
    assert.match(badMode.stderr, /invalid choice: 'bogus'/)

    const badArgs = runPcap(['--file', FIXTURE.pcapPath, '--max-packets', '0'])
    assert.equal(badArgs.status, 2)
    assert.match(badArgs.stderr, /--max-packets 必须 >= 1/)
  } finally {
    rmSync(workDir, { recursive: true, force: true })
  }
})

test('pcap_triage: max-packets/max-seconds/output limits are marked and output stays bounded', () => {
  const limited = runPcap(['--file', FIXTURE.pcapPath, '--max-packets', '2', '--mode', 'overview'])
  assertOk(limited, 'max-packets')
  assert.match(limited.stdout, /packets: 2 processed/)
  assert.match(limited.stdout, /limits: max_packets=2 max_seconds=20 top=20; reached=max_packets/)
  assert.match(limited.stdout, /limit_note: 已到上限/)
  assert.equal(limited.stdout.includes('top_conversations'), true)

  const timed = runPcap(['--file', FIXTURE.pcapPath, '--max-seconds', '0.000001', '--mode', 'overview'])
  assertOk(timed, 'max-seconds')
  assert.match(timed.stdout, /limits: max_packets=50000 max_seconds=1e-06 top=20; reached=max_seconds/)
  assert.match(timed.stdout, /limit_note: 已到上限/)

  const bounded = runPcap(['--file', FIXTURE.pcapPath, '--max-output-bytes', '1024'])
  assertOk(bounded, 'bounded output')
  assert.ok(Buffer.byteLength(bounded.stdout, 'utf8') <= 1024)
  assert.match(bounded.stdout, /\[output truncated: limit=1024 bytes/)
})

test('pcap_triage: pcapng works when scapy is present; missing scapy fails clearly', async t => {
  const scapyProbe = spawnSync(PYTHON, ['-c', 'import scapy'], { encoding: 'utf8', timeout: 30_000 })
  if (scapyProbe.status !== 0) {
    t.skip('scapy not installed; pcapng fallback test skipped (classic pcap tests still cover pure Python parsing)')
    return
  }
  const pcapngPath = join(FIXTURE.dir, 'sample.pcapng')
  const generator = `
from scapy.all import Ether, IP, UDP, DNS, DNSQR, wrpcapng
pkts = [
    Ether()/IP(src="10.9.0.1", dst="10.9.0.2")/UDP(sport=53000, dport=53)/DNS(id=0x2222, rd=1, qd=DNSQR(qname="ng.test")),
]
wrpcapng(r"${pcapngPath}", pkts)
`
  const generated = spawnSync(PYTHON, ['-c', generator], { encoding: 'utf8', timeout: 60_000 })
  assert.equal(generated.status, 0, `pcapng generator failed: ${generated.stderr}`)
  const result = runPcap(['--file', pcapngPath, '--mode', 'dns'])
  assertOk(result, 'pcapng')
  assert.match(result.stdout, /format: pcapng/)
  assert.match(result.stdout, /packets: 1 processed/)
  assert.match(result.stdout, /QUERY id=0x2222 A ng\.test/)

  // `python -S` hides site-packages, simulating a host without scapy:
  // classic pcap must still parse, while pcapng must fail with a clear message.
  const noScapyClassic = runPcap(['--file', FIXTURE.pcapPath, '--mode', 'overview'], { pythonArgs: ['-S'] })
  assertOk(noScapyClassic, 'classic pcap without scapy')
  assert.match(noScapyClassic.stdout, /packets: 6 processed/)
  const noScapyNg = runPcap(['--file', pcapngPath, '--mode', 'overview'], { pythonArgs: ['-S'] })
  assert.equal(noScapyNg.status, 2)
  assert.equal(noScapyNg.stdout, '')
  assert.match(noScapyNg.stderr, /pcapng 需要 scapy/)

  // Through the tool layer (HOME=cwd) scapy must not leave ~/.cache/scapy behind.
  const noWriteDir = mkdtempSync(join(tmpdir(), 'baton-pcapng-nowrite-'))
  try {
    const layer = defaultToolLayer()
    layer.cli_tools.pcap_triage = {
      title: 'pcap',
      description: 'pcap',
      scope: 'local',
      path: SCRIPT,
      args_template: '--file {filename} --mode {mode}',
      timeout_secs: 30,
      requires_materials: true,
      use_sudo: false,
      enabled: true,
      tags: ['forensics', 'pcap', 'readonly'],
    }
    const manager = ToolManager.fromLayer(layer)
    const res = await executeLocalCliTool(
      manager,
      'pcap_triage',
      { filename: pcapngPath, mode: 'overview' },
      { cwd: noWriteDir },
    )
    assert.equal(res.ok, true)
    assert.match(res.stdout, /packets: 1 processed/)
    assert.deepEqual(readdirSync(noWriteDir), [], 'pcapng parse must not write caches into HOME/cwd')
  } finally {
    rmSync(noWriteDir, { recursive: true, force: true })
  }
})

test('pcap_triage: installer catalog + configure_tools.py reproduce the tool entry and wrapper', () => {
  const workDir = mkdtempSync(join(tmpdir(), 'baton-pcap-install-'))
  try {
    const outToml = join(workDir, 'tools.toml')
    const wrappers = join(workDir, 'wrappers')
    const configured = spawnSync(
      PYTHON,
      [CONFIGURE_TOOLS, '--catalog', CATALOG, '--output', outToml, '--wrappers-dir', wrappers, '--list-missing'],
      { encoding: 'utf8', timeout: 30_000 },
    )
    assert.equal(configured.status, 0, `configure_tools failed: ${configured.stderr}`)
    const toml = readFileSync(outToml, 'utf8')
    assert.match(toml, /\[cli_tools\.pcap_triage\]/)
    assert.match(toml, /args_template = "--file \{filename\} --mode \{mode\}"/)
    assert.match(toml, /tags = \["forensics", "pcap", "readonly"\]/)
    const wrapper = join(wrappers, 'pcap-triage')
    assert.equal(statSync(wrapper).isFile(), true)
    const wrapperRun = spawnSync(wrapper, ['--file', FIXTURE.pcapPath, '--mode', 'overview'], {
      cwd: FIXTURE.dir,
      encoding: 'utf8',
      timeout: 30_000,
    })
    assert.equal(wrapperRun.status, 0, `wrapper failed: ${wrapperRun.stderr}`)
    assert.match(wrapperRun.stdout, /packets: 6 processed/)
  } finally {
    rmSync(workDir, { recursive: true, force: true })
  }
})

test('pcap_triage: baton_tool_run-style layer executes it and emits overview hints on failure', async () => {
  const layer = defaultToolLayer()
  layer.cli_tools.pcap_triage = {
    title: 'pcap 只读分诊',
    description: 'Read-only pcap triage',
    scope: 'local',
    path: SCRIPT,
    args_template: '--file {filename} --mode {mode}',
    prompt_usage: 'filename=绝对路径；mode=overview 等',
    timeout_secs: 30,
    requires_materials: true,
    use_sudo: false,
    enabled: true,
    tags: ['forensics', 'pcap', 'readonly'],
  }
  const manager = ToolManager.fromLayer(layer)
  const ok = await executeLocalCliTool(
    manager,
    'pcap_triage',
    { filename: FIXTURE.pcapPath, mode: 'overview' },
    { cwd: FIXTURE.dir },
  )
  assert.equal(ok.ok, true)
  assert.equal(ok.exit_code, 0)
  assert.match(ok.stdout, /packets: 6 processed/)
  assert.equal(ok.hints, undefined)
  assert.ok(ok.command.startsWith(`'${SCRIPT}'`))
  assert.equal(ok.command.includes(`--file '${FIXTURE.pcapPath}'`), true)

  // Invalid mode -> non-zero exit; hints point back to overview/all-ports triage.
  const failed = await executeLocalCliTool(
    manager,
    'pcap_triage',
    { filename: FIXTURE.pcapPath, mode: 'bogus' },
    { cwd: FIXTURE.dir },
  )
  assert.equal(failed.ok, false)
  assert.equal(failed.exit_code, 2)
  assert.match(failed.stderr, /invalid choice/)
  const pcapHint = failed.hints?.find(hint => hint.includes('pcap 分诊提示'))
  assert.ok(pcapHint, 'pcap failure should include pcap triage hint')
  assert.ok(pcapHint.includes('overview'))
  assert.ok(pcapHint.includes('全部端口'))

  // A successful run that hit the script's own packet limit still gets a hint
  // (the script exits 0 and marks reached=max_packets).
  layer.cli_tools.pcap_limited = {
    ...layer.cli_tools.pcap_triage,
    title: 'pcap limited',
    description: 'pcap with fixed max-packets',
    args_template: '--file {filename} --mode {mode} --max-packets 2',
  }
  const limitedManager = ToolManager.fromLayer(layer)
  const limited = await executeLocalCliTool(
    limitedManager,
    'pcap_limited',
    { filename: FIXTURE.pcapPath, mode: 'overview' },
    { cwd: FIXTURE.dir },
  )
  assert.equal(limited.ok, true)
  assert.match(limited.stdout, /reached=max_packets/)
  const limitHint = limited.hints?.find(hint => hint.includes('pcap 分诊提示'))
  assert.ok(limitHint, 'reached=max_packets should include pcap triage hint')
  assert.ok(limitHint.includes('overview'))

  // A valid pcap with zero packets is "empty" for triage purposes (exit 0)
  // and must surface the same overview/all-ports hint.
  const emptyPcap = join(FIXTURE.dir, 'empty-valid.pcap')
  const header = Buffer.alloc(24)
  header.writeUInt32LE(0xa1b2c3d4, 0)
  header.writeUInt16LE(2, 4)
  header.writeUInt16LE(4, 6)
  header.writeUInt32LE(65535, 16)
  header.writeUInt32LE(1, 20)
  writeFileSync(emptyPcap, header)
  try {
    const empty = await executeLocalCliTool(
      manager,
      'pcap_triage',
      { filename: emptyPcap, mode: 'overview' },
      { cwd: FIXTURE.dir },
    )
    assert.equal(empty.ok, true)
    assert.match(empty.stdout, /packets: 0 processed/)
    const emptyHint = empty.hints?.find(hint => hint.includes('pcap 分诊提示'))
    assert.ok(emptyHint, 'zero-packet pcap should include pcap triage hint')
    assert.ok(emptyHint.includes('全部端口'))
  } finally {
    rmSync(emptyPcap, { force: true })
  }

  // extra_args is not opened for pcap_triage.
  const rejected = await executeLocalCliTool(
    manager,
    'pcap_triage',
    { filename: FIXTURE.pcapPath, mode: 'overview', extra_args: ['--max-packets', '1'] },
    { cwd: FIXTURE.dir },
  )
  assert.equal(rejected.ok, false)
  assert.ok(rejected.error?.includes('不支持 extra_args'))
})
