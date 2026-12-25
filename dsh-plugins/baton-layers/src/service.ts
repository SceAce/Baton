/** Local embedding-service supervisor.
 *
 * The fingerprint `local_model` backend talks to an OpenAI-compatible
 * `/v1/embeddings` endpoint. Baton ships that endpoint as a Python script
 * (`scripts/fingerprint/serve_embeddings.py`, loopback by default). The panel
 * can start/stop that script as a child process so users do not have to run a
 * terminal beside DSH.
 *
 * Safety rules:
 * - Only start a process we launched ourselves; never kill an unknown listener.
 * - Only bind loopback hosts (a wider bind would expose the service).
 * - Argv is built from a fixed script path plus validated `--host/--port`;
 *   nothing is interpolated through a shell.
 * - Health is probed over HTTP; the health payload is not trusted beyond
 *   reading its status/ok fields as plain data.
 */
import { spawn, type ChildProcess } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'

export type EmbeddingServiceState = 'stopped' | 'starting' | 'running' | 'stopping' | 'error'

export interface EmbeddingServiceConfig {
  /** Whether the panel should be allowed to supervise the process. */
  enabled: boolean
  /** Start the service automatically when the web profile loads. */
  auto_start: boolean
  /** Python interpreter that has torch/transformers installed (absolute path preferred). */
  python_path?: string
  /** Script to run; defaults to the Baton repo script when present. */
  script_path?: string
  /** Host passed to the script; loopback only. */
  host: string
  port: number
  /** Extra argv appended verbatim (no shell interpolation). */
  extra_args: string[]
  /** How long to wait for /health before reporting failure. */
  start_timeout_secs: number
}

const LOOPBACK_HOSTS = new Set(['127.0.0.1', 'localhost', '::1'])

function firstExistingFile(candidates: Array<string | undefined>): string | undefined {
  for (const candidate of candidates) {
    if (!candidate || !candidate.trim()) continue
    try {
      if (statSync(candidate).isFile()) return candidate
    } catch {
      // try next candidate
    }
  }
  return undefined
}

/**
 * Machine defaults, probed once at module load. Order: explicit env override,
 * then the fp-venv layout described in scripts/fingerprint/README.md. A
 * missing candidate stays undefined so the panel can show a concrete hint
 * rather than failing at spawn time.
 */
const PROBED_DEFAULTS: { python_path?: string; script_path?: string } = (() => {
  const home = process.env.HOME ?? ''
  return {
    python_path: firstExistingFile([
      process.env.BATON_FP_PYTHON,
      `${home}/Tools/Model/fp-venv/bin/python`,
      '/home/sceace/Tools/Model/fp-venv/bin/python',
    ]),
    script_path: firstExistingFile([
      process.env.BATON_FP_SCRIPT,
      `${home}/ProJect/Baton/scripts/fingerprint/serve_embeddings.py`,
      '/home/sceace/ProJect/Baton/scripts/fingerprint/serve_embeddings.py',
    ]),
  }
})()

export function defaultEmbeddingServiceConfig(): EmbeddingServiceConfig {
  return {
    enabled: true,
    auto_start: true,
    python_path: PROBED_DEFAULTS.python_path,
    script_path: PROBED_DEFAULTS.script_path,
    host: '127.0.0.1',
    port: 8090,
    extra_args: [],
    start_timeout_secs: 120,
  }
}

/** Validate a service config; returns a normalized copy or throws. */
export function normalizeEmbeddingServiceConfig(raw: Partial<EmbeddingServiceConfig>): EmbeddingServiceConfig {
  const base = defaultEmbeddingServiceConfig()
  const next: EmbeddingServiceConfig = {
    enabled: raw.enabled ?? base.enabled,
    auto_start: raw.auto_start ?? base.auto_start,
    python_path: typeof raw.python_path === 'string' && raw.python_path.trim() ? raw.python_path.trim() : base.python_path,
    script_path: typeof raw.script_path === 'string' && raw.script_path.trim() ? raw.script_path.trim() : base.script_path,
    host: typeof raw.host === 'string' && raw.host.trim() ? raw.host.trim() : base.host,
    port: Number.isInteger(raw.port) ? (raw.port as number) : base.port,
    extra_args: Array.isArray(raw.extra_args) ? raw.extra_args.filter((item): item is string => typeof item === 'string') : [],
    start_timeout_secs: Number.isInteger(raw.start_timeout_secs) ? (raw.start_timeout_secs as number) : base.start_timeout_secs,
  }
  if (!LOOPBACK_HOSTS.has(next.host)) {
    throw new Error(`embedding_service.host 仅允许 loopback 地址（${[...LOOPBACK_HOSTS].join(' / ')}）`)
  }
  if (next.port < 1 || next.port > 65535) {
    throw new Error('embedding_service.port 必须在 1..65535')
  }
  if (next.start_timeout_secs < 1 || next.start_timeout_secs > 600) {
    throw new Error('embedding_service.start_timeout_secs 必须在 1..600')
  }
  return next
}

/**
 * Whether the plugin should try to bring the embedding service up on load.
 *
 * Only `local_model` needs the loopback embedding endpoint; `embedding` points
 * at a remote service and `local` does not embed at all. The config URL must
 * point at the same loopback endpoint the supervisor would bind, otherwise
 * starting a process would not help the configured fingerprint backend.
 */
export function shouldAutoStart(
  fingerprint: { mode: string; base_url?: string },
  service: EmbeddingServiceConfig,
): boolean {
  if (!service.enabled || !service.auto_start) return false
  if (fingerprint.mode !== 'local_model') return false
  const raw = (fingerprint.base_url ?? '').trim()
  if (!raw) return false
  let url: URL
  try {
    url = new URL(raw)
  } catch {
    return false
  }
  if (!['http:', 'https:'].includes(url.protocol)) return false
  const urlHost = url.hostname.replace(/^\[|\]$/g, '').toLowerCase()
  if (!LOOPBACK_HOSTS.has(urlHost)) return false
  // The supervisor binds `service.host`; `localhost` is interchangeable with
  // either loopback literal, but 127.0.0.1 and ::1 are different sockets.
  const bindHost = service.host.toLowerCase()
  const hostMatches = urlHost === bindHost
    ? true
    : (urlHost === 'localhost' || bindHost === 'localhost')
  if (!hostMatches) return false
  const urlPort = url.port ? Number(url.port) : (url.protocol === 'https:' ? 443 : 80)
  return urlPort === service.port
}

export interface EmbeddingServiceStatus {
  state: EmbeddingServiceState
  /** True when the HTTP endpoint answers /health successfully. */
  healthy: boolean
  /** True when this plugin supervises a live child process. */
  managed: boolean
  pid?: number
  host: string
  port: number
  base_url: string
  script_path?: string
  python_path?: string
  /** Last failure or exit message (plain text). */
  error?: string
  /** Tail of the child's stderr/stdout (bounded, plain text). */
  log_tail: string
  started_at?: string
  /** Whether the configured script/python exist on disk. */
  script_exists: boolean
  python_exists: boolean
}

export interface EmbeddingServiceDeps {
  fetch?: typeof fetch
  spawn?: typeof spawn
  now?: () => Date
}

const LOG_LIMIT = 8 * 1024

/** Supervises one local embedding child process. */
export class EmbeddingServiceSupervisor {
  private child?: ChildProcess
  /** Guards against two concurrent start() calls spawning two models. */
  private starting = false
  /** Set by dispose(); a start in flight must abort and reap its child. */
  private disposed = false
  private state: EmbeddingServiceState = 'stopped'
  private error?: string
  private log = ''
  private startedAt?: string
  /** Endpoint the live child actually bound; null while stopped. */
  private runningEndpoint?: { host: string; port: number }
  private readonly deps: Required<Pick<EmbeddingServiceDeps, 'fetch' | 'spawn'>>
  private readonly now: () => Date

  constructor(deps: EmbeddingServiceDeps = {}) {
    this.deps = {
      fetch: deps.fetch ?? ((...args) => fetch(...args)),
      spawn: deps.spawn ?? spawn,
    }
    this.now = deps.now ?? (() => new Date())
  }

  baseUrl(config: EmbeddingServiceConfig): string {
    const host = config.host === '::1' ? '[::1]' : config.host
    return `http://${host}:${config.port}`
  }

  /** Endpoint a status read should probe: the live child's, else the config's. */
  private probeEndpoint(config: EmbeddingServiceConfig): { host: string; port: number } {
    const managed = this.child !== undefined && this.child.exitCode === null && !this.child.killed
    return managed && this.runningEndpoint ? this.runningEndpoint : { host: config.host, port: config.port }
  }

  /** Probe /health at the endpoint the panel is reporting; never throws. */
  async probeHealth(config: EmbeddingServiceConfig): Promise<boolean> {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), 2500)
    try {
      const endpoint = this.probeEndpoint(config)
      const response = await this.deps.fetch(`${this.baseUrl({ ...config, ...endpoint })}/health`, {
        method: 'GET',
        signal: controller.signal,
      })
      return response.ok
    } catch {
      return false
    } finally {
      clearTimeout(timer)
    }
  }

  status(config: EmbeddingServiceConfig, healthy: boolean): EmbeddingServiceStatus {
    const managed = this.child !== undefined && this.child.exitCode === null && !this.child.killed
    // A child keeps the endpoint it was started with. Once the config is
    // edited, report the live endpoint rather than the one that is not
    // listening, so "managed + healthy=false" cannot mislead the panel.
    const endpoint = managed && this.runningEndpoint ? this.runningEndpoint : { host: config.host, port: config.port }
    return {
      state: managed && healthy && this.state === 'starting' ? 'running' : this.state,
      healthy,
      managed,
      pid: managed ? this.child?.pid : undefined,
      host: endpoint.host,
      port: endpoint.port,
      base_url: this.baseUrl({ ...config, ...endpoint }),
      script_path: config.script_path,
      python_path: config.python_path,
      error: this.error,
      log_tail: this.log.slice(-LOG_LIMIT),
      started_at: this.startedAt,
      script_exists: Boolean(config.script_path && existsSync(config.script_path)),
      python_exists: Boolean(config.python_path && existsSync(config.python_path)),
    }
  }

  private appendLog(chunk: Buffer | string): void {
    const text = typeof chunk === 'string' ? chunk : chunk.toString('utf8')
    this.log = (this.log + text).slice(-LOG_LIMIT)
  }

  /**
   * Bring the embedding service up on plugin load, without ever blocking the
   * profile or throwing into the host plugin pipeline.
   *
   * Rules:
   * - disabled / auto_start=false / already shutting down -> skipped;
   * - an endpoint that already answers /health is left alone (external or
   *   previously managed), never adopted or restarted;
   * - spawn failures are recorded on the supervisor so the panel can show the
   *   reason, and resolved instead of rejected.
   */
  async ensureStarted(
    config: EmbeddingServiceConfig,
  ): Promise<{ result: 'healthy' | 'started' | 'skipped' | 'failed'; error?: string }> {
    if (this.disposed || !config.enabled || !config.auto_start) return { result: 'skipped' }
    if (this.starting) return { result: 'skipped' }
    if (this.child && this.child.exitCode === null && !this.child.killed) {
      return { result: 'healthy' }
    }
    try {
      if (await this.probeHealth(config)) return { result: 'healthy' }
    } catch {
      // A failed probe just means "not listening"; start below.
    }
    try {
      await this.start(config)
      return { result: 'started' }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      // A health check may have succeeded between our probe and start()
      // (or another process came up): treat a now-healthy endpoint as success
      // rather than reporting a spurious adopt-refusal error.
      try {
        if (await this.probeHealth(config)) {
          this.error = undefined
          return { result: 'healthy' }
        }
      } catch {
        // Fall through to report the original start failure.
      }
      // start() throws before recording a reason when the script/interpreter
      // is missing; keep the failure visible to the panel either way.
      if (!this.error) this.error = `嵌入服务自动启动失败：${message}`
      return { result: 'failed', error: this.error }
    }
  }

  /** Start the child process and wait for /health; throws on failure. */
  async start(config: EmbeddingServiceConfig): Promise<void> {
    if (!config.enabled) throw new Error('embedding_service 已禁用（enabled = false）')
    // Claim the start slot before any await so two clicks cannot both pass
    // the checks below and spawn two models.
    if (this.starting) throw new Error('嵌入服务正在启动中，请稍候')
    this.starting = true
    try {
      if (this.child && this.child.exitCode === null && !this.child.killed) {
        throw new Error('嵌入服务进程已由本面板启动，无需重复启动')
      }
      if (!config.script_path || !existsSync(config.script_path)) {
        throw new Error('未找到 serve_embeddings.py：请在面板中设置 embedding_service.script_path')
      }
      if (!config.python_path || !existsSync(config.python_path)) {
        throw new Error('未找到 Python 解释器：请在面板中设置 embedding_service.python_path（需已安装 torch/transformers）')
      }
      if (await this.probeHealth(config)) {
        throw new Error(`端口 ${config.port} 上已有服务响应 /health，可能由外部启动；为安全起见不接管外部进程`)
      }
      await this.startChild(config)
    } finally {
      this.starting = false
    }
  }

  private async startChild(config: EmbeddingServiceConfig): Promise<void> {
    this.error = undefined
    this.log = ''
    this.startedAt = this.now().toISOString()
    this.runningEndpoint = { host: config.host, port: config.port }
    this.state = 'starting'
    const args = [
      config.script_path,
      '--host', config.host,
      '--port', String(config.port),
      ...config.extra_args,
    ]
    let child: ChildProcess
    try {
      child = this.deps.spawn(config.python_path, args, {
        stdio: ['ignore', 'pipe', 'pipe'],
        // A detached process group lets stop() terminate the whole tree with a
        // single signal, and keeps Ctrl-C in DSH from orphaning the model.
        detached: true,
      })
    } catch (error) {
      this.state = 'error'
      this.error = `无法启动嵌入服务：${(error as Error).message}`
      this.runningEndpoint = undefined
      throw new Error(this.error)
    }
    this.child = child
    child.stdout?.on('data', chunk => this.appendLog(chunk))
    child.stderr?.on('data', chunk => this.appendLog(chunk))
    child.on('error', error => {
      // Ignore a late error from a child this supervisor already replaced.
      if (this.child !== child) return
      this.state = 'error'
      this.error = `嵌入服务进程错误：${error.message}`
    })
    child.on('exit', (code, signal) => {
      // Only the current child may touch the supervisor's state: an old
      // process reaped after a timeout must not clear a newer child.
      if (this.child !== child) return
      // A child that exits while /health is still being awaited never became
      // the service, whatever its exit code; keep the reason visible.
      if (this.state === 'starting') {
        this.state = 'error'
        this.error = `嵌入服务进程在启动期间退出（code=${code ?? 'null'} signal=${signal ?? 'null'}）`
      } else if (this.state === 'stopping') {
        // A requested stop is success whatever the signal.
        this.state = 'stopped'
      } else if (this.state !== 'error') {
        this.state = code === 0 ? 'stopped' : 'error'
        if (code !== 0) this.error = `嵌入服务进程退出（code=${code ?? 'null'} signal=${signal ?? 'null'}）`
      }
      this.child = undefined
      this.runningEndpoint = undefined
    })

    const deadline = Date.now() + config.start_timeout_secs * 1000
    while (Date.now() < deadline) {
      // A child that exits before /health (e.g. a crash or --help) must fail
      // fast: waiting out the full timeout would block the panel and hide the
      // real cause behind a misleading health message.
      if (this.disposed) {
        await this.stopInternal()
        throw new Error('插件已卸载，已中止嵌入服务启动')
      }
      if (this.state !== 'starting') {
        const tail = this.log.trim().split('\n').slice(-6).join('\n')
        throw new Error(`${this.error ?? '嵌入服务启动失败'}${tail ? `\n${tail}` : ''}`)
      }
      if (await this.probeHealth(config)) {
        this.state = 'running'
        return
      }
      await new Promise(resolve => setTimeout(resolve, 500))
    }
    this.state = 'error'
    this.error = `嵌入服务在 ${config.start_timeout_secs}s 内未通过 /health 检查（模型加载可能较慢，可增大 start_timeout_secs）`
    await this.stopInternal(true)
    throw new Error(this.error)
  }

  /** Stop only the process this supervisor started; no-op otherwise. */
  async stop(): Promise<boolean> {
    if (this.starting) throw new Error('嵌入服务正在启动中，请等启动结束后再停止')
    const child = this.child
    if (!child || child.exitCode !== null) {
      this.state = 'stopped'
      this.child = undefined
      // A stale failure describes a process that no longer exists.
      this.error = undefined
      this.startedAt = undefined
      return false
    }
    this.state = 'stopping'
    await this.stopInternal()
    this.error = undefined
    this.startedAt = undefined
    return true
  }

  /**
   * Terminate the child and settle into a final state.
   * @param keepFailure - true when the caller is reporting a failure it just
   *   recorded (start timeout); false for a requested stop, which succeeds.
   */
  private async stopInternal(keepFailure = false): Promise<void> {
    const child = this.child
    if (!child) return
    let exitedResolve: (() => void) | undefined
    const exited = new Promise<void>(resolve => {
      exitedResolve = resolve
      if (child.exitCode !== null) { resolve(); return }
    })
    const onExit = (): void => { exitedResolve?.() }
    child.once('exit', onExit)
    try {
      if (child.pid !== undefined && child.spawnargs.length > 0 && child.exitCode === null) {
        // Negative pid signals the whole detached group.
        process.kill(-child.pid, 'SIGTERM')
      } else {
        child.kill('SIGTERM')
      }
    } catch {
      try { child.kill('SIGTERM') } catch { /* already gone */ }
    }
    const timer = setTimeout(() => {
      try {
        if (child.pid !== undefined) process.kill(-child.pid, 'SIGKILL')
        else child.kill('SIGKILL')
      } catch { /* ignore */ }
    }, 8000)
    // Never wait on an exit event forever: an unkillable or already-reaped
    // child would otherwise hold the panel route open indefinitely.
    let waitTimer: NodeJS.Timeout | undefined
    await Promise.race([
      exited,
      new Promise<void>(resolve => { waitTimer = setTimeout(resolve, 12_000) }),
    ])
    clearTimeout(timer)
    if (waitTimer !== undefined) clearTimeout(waitTimer)
    // Drop our wait listener and detach the process: the child's own 'exit'
    // handler already refuses to act once it is no longer `this.child`.
    child.removeListener('exit', onExit)
    if (this.child === child) {
      this.child = undefined
      this.runningEndpoint = undefined
    }
    this.state = keepFailure ? 'error' : 'stopped'
  }

  /**
   * Terminate on plugin unload; never throws and never leaves an unhandled
   * rejection. A start in flight is flagged so its polling loop reaps the
   * child instead of leaving a ~1 GB model behind.
   */
  dispose(): void {
    this.disposed = true
    if (this.starting) {
      // startChild checks `disposed` on its next tick and calls stopInternal.
      return
    }
    this.stop().catch(() => { /* best effort on unload */ })
  }
}
