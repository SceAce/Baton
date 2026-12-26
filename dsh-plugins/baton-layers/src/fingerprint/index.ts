import type {
  FingerprintCandidate,
  FingerprintConfig,
  FingerprintInput,
  FingerprintMatchOptions,
  FingerprintResult,
  KbLoadStatus,
  ModelUsage,
  SharePolicy,
} from '../types.ts'
import type { ModelRouter } from '../llm.ts'
import { FUSION_KEYWORD_MIN_SCORE, fuseCandidates, poolLimit } from './fusion.ts'
import {
  matchEmbedding,
  matchEmbeddingText,
} from './embedding.ts'
import {
  KbCache,
  loadKb,
  matchLocal,
  matchTextLocal,
  scoreCandidates,
  scoreTextCandidates,
} from './local.ts'
import { IndexCache, cachedIndex, matchLocalModel, matchLocalModelText } from './local_model.ts'
import { loadedStatus, notLoaded, outboundAllowed } from './release.ts'
import {
  collectMaterialEvidence,
  isTrapCandidate,
  mergeTrapQuery,
  selectTrapCandidates,
  suggestTrapQuery,
  trapConfigFor,
  trapTimeoutMs,
  TRAP_MAX_CANDIDATES,
  type TrapSuggestion,
} from './trap_suggest.ts'

function failure(status: FingerprintResult['status'], backend: string, error: string): FingerprintResult {
  return { status, candidates: [], backend, error, duration_ms: 0, external_calls: 0 }
}

function isFailure(status: FingerprintResult['status']): boolean {
  return status === 'unconfigured' || status === 'timeout' || status === 'error'
}

/** Sum token/call accounting when the trap supplement made an extra call. */
function mergeUsage(primary: ModelUsage | undefined, extra: ModelUsage | undefined): ModelUsage | undefined {
  if (!extra) return primary
  if (!primary) return { ...extra }
  const sum = (a: number | null | undefined, b: number | null | undefined): number | null => {
    if (a == null && b == null) return null
    return (a ?? 0) + (b ?? 0)
  }
  return {
    ...primary,
    prompt_tokens: sum(primary.prompt_tokens, extra.prompt_tokens),
    completion_tokens: sum(primary.completion_tokens, extra.completion_tokens),
    cost_usd: (primary.cost_usd ?? 0) + (extra.cost_usd ?? 0),
    calls: (primary.calls ?? 0) + (extra.calls ?? 0),
    latency_ms:
      primary.latency_ms !== undefined || extra.latency_ms !== undefined
        ? (primary.latency_ms ?? 0) + (extra.latency_ms ?? 0)
        : undefined,
  }
}

/** Resolve undefined on timeout; a late rejection is already handled by Promise.race. */
async function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T | undefined> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<undefined>(resolve => {
    timer = setTimeout(() => resolve(undefined), Math.max(1, ms))
    ;(timer as unknown as { unref?: () => void }).unref?.()
  })
  try {
    return await Promise.race([promise, timeout])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

function effectiveEmbeddingConfig(
  config: FingerprintConfig,
  router: ModelRouter | undefined,
): FingerprintConfig {
  const effective: FingerprintConfig = { ...config }
  if (effective.mode === 'embedding' || effective.mode === 'local_model') {
    const needsFields =
      !effective.base_url?.trim() ||
      !effective.model?.trim() ||
      (!effective.api_key?.trim() && !effective.api_key_env?.trim())
    if (needsFields && router) {
      try {
        const member = router.resolveRole('embedding').members[0]
        if (member) {
          if (!effective.base_url?.trim()) effective.base_url = member.provider.base_url
          if (!effective.model?.trim()) effective.model = member.model.model
          if (!effective.api_key?.trim() && !effective.api_key_env?.trim()) {
            effective.api_key = member.provider.api_key
            effective.api_key_env = member.provider.api_key_env
          }
        }
      } catch {
        // Leave unconfigured; match will report the missing fields.
      }
    }
  }
  return effective
}

/** Fingerprint service (port of Rust FingerprintService). */
export class FingerprintService {
  private config: FingerprintConfig
  private readonly router?: ModelRouter
  private readonly kbCache = new KbCache()
  private readonly indexCache = new IndexCache()
  private status?: KbLoadStatus

  constructor(config: FingerprintConfig, router?: ModelRouter) {
    this.config = config
    this.router = router
  }

  getConfig(): FingerprintConfig {
    return this.config
  }

  reconfigure(config: FingerprintConfig): void {
    this.config = config
    this.kbCache.clear()
    this.indexCache.clear()
    this.status = undefined
  }

  private snapshot(): FingerprintConfig {
    return effectiveEmbeddingConfig(this.config, this.router)
  }

  backendName(): string {
    const config = this.snapshot()
    switch (config.mode) {
      case 'local':
        return 'local-keyword'
      case 'embedding':
        return config.model?.trim() ? `embedding:${config.model.trim()}` : 'embedding:unconfigured'
      case 'local_model':
        return config.model?.trim()
          ? `local-model:${config.model.trim()}`
          : 'local-model:unconfigured'
      case 'unconfigured':
        return 'unconfigured'
    }
  }

  isConfigured(): boolean {
    const config = this.snapshot()
    switch (config.mode) {
      case 'local':
        return true
      case 'embedding':
      case 'local_model':
        return Boolean(config.base_url?.trim() && config.model?.trim())
      case 'unconfigured':
        return false
    }
  }

  /** Current load status; before first load returns not_loaded without touching disk. */
  kbLoadStatus(): KbLoadStatus {
    return this.status ?? notLoaded(this.config)
  }

  private loadKbWithStatus(config: FingerprintConfig) {
    try {
      const entries = this.kbCache.load(config)
      this.status = loadedStatus(config, entries.length)
      return { ok: true as const, entries }
    } catch (error) {
      const message = (error as Error).message
      this.status = loadedStatus(config, 0, message)
      return { ok: false as const, error: message }
    }
  }

  /** Local-only health probe (never performs embedding HTTP calls). */
  localStatus(): { ok: boolean; status: KbLoadStatus } {
    const config = this.config
    if (config.mode === 'unconfigured') {
      const status: KbLoadStatus = {
        ...notLoaded(config),
        state: 'error',
        error: '指纹服务未配置（mode=unconfigured）',
      }
      this.status = status
      return { ok: false, status }
    }
    if (config.mode === 'local') {
      const loaded = this.loadKbWithStatus(this.snapshot())
      return { ok: loaded.ok, status: this.kbLoadStatus() }
    }
    // embedding / local_model: validation is local; no network.
    const configEffective = this.snapshot()
    if (!configEffective.base_url?.trim() || !configEffective.model?.trim()) {
      const status: KbLoadStatus = {
        ...notLoaded(config),
        state: 'error',
        error: '指纹服务未配置：需要同时配置 base_url 与 model',
      }
      this.status = status
      return { ok: false, status }
    }
    try {
      const loaded = this.loadKbWithStatus(configEffective)
      if (!loaded.ok) return { ok: false, status: this.kbLoadStatus() }
      if (configEffective.mode === 'local_model' && configEffective.index_path) {
        // Validate index metadata without network.
        cachedIndex(configEffective, this.indexCache)
      }
      return { ok: true, status: this.kbLoadStatus() }
    } catch (error) {
      const status: KbLoadStatus = {
        ...notLoaded(config),
        state: 'error',
        error: (error as Error).message,
      }
      this.status = status
      return { ok: false, status }
    }
  }

  private applyMaterialFusion(
    config: FingerprintConfig,
    entries: ReturnType<KbCache['load']>,
    input: FingerprintInput,
    result: FingerprintResult,
  ): void {
    if (
      !config.fusion ||
      !(config.mode === 'embedding' || config.mode === 'local_model') ||
      isFailure(result.status)
    ) {
      return
    }
    const limit = poolLimit(config)
    const keyword = scoreCandidates(entries, input, FUSION_KEYWORD_MIN_SCORE, limit)
    const semantic = result.candidates
    result.candidates = fuseCandidates(semantic, keyword, config.max_candidates)
    result.status = result.candidates.length ? 'ok' : 'no_match'
    result.backend = `hybrid:${result.backend}`
  }

  private applyTextFusion(
    config: FingerprintConfig,
    entries: ReturnType<KbCache['load']>,
    text: string,
    result: FingerprintResult,
  ): void {
    if (
      !config.fusion ||
      !(config.mode === 'embedding' || config.mode === 'local_model') ||
      isFailure(result.status)
    ) {
      return
    }
    const limit = poolLimit(config)
    const keyword = scoreTextCandidates(entries, text, FUSION_KEYWORD_MIN_SCORE, limit)
    const semantic = result.candidates
    result.candidates = fuseCandidates(semantic, keyword, config.max_candidates)
    result.status = result.candidates.length ? 'ok' : 'no_match'
    result.backend = `hybrid:${result.backend}`
  }

  /**
   * Evidence→symptom trap supplement. Runs at most one extra retrieval after a
   * successful primary match and only fills `trap_candidates` / `trap_query`;
   * `candidates` (primary ranking) is left untouched. Any failure, timeout, or
   * exception in this pass is swallowed so the primary result still returns.
   */
  private async applyTrapSupplement(
    config: FingerprintConfig,
    entries: ReturnType<KbCache['load']>,
    result: FingerprintResult,
    evidenceText: string,
    policy: SharePolicy,
    materialVersionId?: string,
    trapSupplement = true,
  ): Promise<void> {
    if (!trapSupplement || config.trap_supplement === false) return
    if (isFailure(result.status)) return
    let suggestion: TrapSuggestion | undefined
    try {
      suggestion = suggestTrapQuery(evidenceText)
    } catch {
      return
    }
    if (!suggestion) return
    result.trap_query = suggestion.query
    // Primary ranking already exposes a trap card, or the query already states
    // an obvious trap symptom: no second retrieval.
    if (result.candidates.some(isTrapCandidate)) return
    if (!suggestion.shouldSupplement) return

    const timeoutMs = trapTimeoutMs(config)
    const trapConfig = trapConfigFor(config, timeoutMs)
    const secondQuery = mergeTrapQuery(suggestion.query, evidenceText)
    let second: FingerprintResult | undefined
    try {
      const run = (): Promise<FingerprintResult> => {
        switch (trapConfig.mode) {
          case 'local':
            return Promise.resolve(matchTextLocal(trapConfig, entries, secondQuery))
          case 'embedding':
            return matchEmbeddingText(trapConfig, entries, secondQuery, policy)
          case 'local_model':
            // No shared router: a fresh one built from trapConfig keeps this
            // supplementary request bounded by the trap time budget.
            return matchLocalModelText(
              trapConfig,
              undefined,
              entries,
              secondQuery,
              policy,
              this.indexCache,
            )
          case 'unconfigured':
          default:
            return Promise.resolve(
              failure('unconfigured', this.backendName(), '指纹服务未配置（mode=unconfigured）'),
            )
        }
      }
      second = await withTimeout(run(), timeoutMs)
    } catch {
      second = undefined
    }
    if (!second || isFailure(second.status)) return
    // The extra call is real: keep the call/usage accounting honest.
    result.external_calls += second.external_calls
    result.usage = mergeUsage(result.usage, second.usage)
    const trapCandidates: FingerprintCandidate[] = selectTrapCandidates(second.candidates, {
      excludeIds: result.candidates.map(candidate => candidate.kb_id),
      limit: TRAP_MAX_CANDIDATES,
    })
    if (materialVersionId !== undefined) {
      for (const candidate of trapCandidates) candidate.material_version_id = materialVersionId
    }
    result.trap_candidates = trapCandidates
  }

  async matchMaterial(
    input: FingerprintInput,
    policy: SharePolicy,
    options?: FingerprintMatchOptions,
  ): Promise<FingerprintResult> {
    const started = performance.now()
    const backend = this.backendName()
    const config = this.snapshot()
    const loaded =
      config.mode === 'unconfigured'
        ? undefined
        : this.loadKbWithStatus(config)
    const kbError = (error: string): FingerprintResult =>
      failure('error', backend, `无法加载指纹知识库：${error}`)
    let result: FingerprintResult
    switch (config.mode) {
      case 'local': {
        if (!loaded?.ok) result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        else result = matchLocal(config, loaded.entries, input)
        break
      }
      case 'embedding': {
        if (!this.isConfigured()) {
          result = failure(
            'unconfigured',
            backend,
            '指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model',
          )
        } else if (!loaded?.ok) {
          result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        } else {
          try {
            const allowed = outboundAllowed(config)
            if (!allowed) {
              result = failure(
                'unconfigured',
                backend,
                '知识库外发未授权：请显式设置 fingerprint.kb_share_allowed=true，且发布包/策略允许外发',
              )
            } else {
              result = await matchEmbedding(config, loaded.entries, input, policy)
            }
          } catch (error) {
            result = kbError((error as Error).message)
          }
        }
        break
      }
      case 'local_model': {
        if (!this.isConfigured()) {
          result = failure(
            'unconfigured',
            backend,
            '本地模型指纹未配置：local_model 模式需要同时配置 base_url 与 model',
          )
        } else if (!loaded?.ok) {
          result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        } else {
          result = await matchLocalModel(
            config,
            this.router,
            loaded.entries,
            input,
            policy,
            this.indexCache,
          )
        }
        break
      }
      case 'unconfigured':
      default:
        result = failure('unconfigured', backend, '指纹服务未配置（mode=unconfigured）')
    }
    result.backend = backend
    if (loaded?.ok) this.applyMaterialFusion(config, loaded.entries, input, result)
    if (loaded?.ok) {
      const evidence = collectMaterialEvidence(input, {
        includeContent: config.mode !== 'embedding' || input.share_allowed === true,
      })
      await this.applyTrapSupplement(
        config,
        loaded.entries,
        result,
        evidence,
        policy,
        input.material_id,
        options?.trapSupplement !== false,
      )
    }
    result.duration_ms = Math.round(performance.now() - started)
    return result
  }

  async matchText(
    text: string,
    policy: SharePolicy,
    options?: FingerprintMatchOptions,
  ): Promise<FingerprintResult> {
    const started = performance.now()
    const backend = this.backendName()
    const config = this.snapshot()
    const loaded = config.mode === 'unconfigured' ? undefined : this.loadKbWithStatus(config)
    const kbError = (error: string): FingerprintResult =>
      failure('error', backend, `无法加载指纹知识库：${error}`)
    let result: FingerprintResult
    switch (config.mode) {
      case 'local': {
        if (!loaded?.ok) result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        else result = matchTextLocal(config, loaded.entries, text)
        break
      }
      case 'embedding': {
        if (!this.isConfigured()) {
          result = failure(
            'unconfigured',
            backend,
            '指纹嵌入服务未配置：embedding 模式需要同时配置 base_url 与 model',
          )
        } else if (!loaded?.ok) {
          result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        } else {
          try {
            const allowed = outboundAllowed(config)
            if (!allowed) {
              result = failure(
                'unconfigured',
                backend,
                '知识库外发未授权：请显式设置 fingerprint.kb_share_allowed=true，且发布包/策略允许外发',
              )
            } else {
              result = await matchEmbeddingText(config, loaded.entries, text, policy)
            }
          } catch (error) {
            result = kbError((error as Error).message)
          }
        }
        break
      }
      case 'local_model': {
        if (!this.isConfigured()) {
          result = failure(
            'unconfigured',
            backend,
            '本地模型指纹未配置：local_model 模式需要同时配置 base_url 与 model',
          )
        } else if (!loaded?.ok) {
          result = kbError(loaded && 'error' in loaded ? loaded.error : '知识库未加载')
        } else {
          result = await matchLocalModelText(
            config,
            this.router,
            loaded.entries,
            text,
            policy,
            this.indexCache,
          )
        }
        break
      }
      case 'unconfigured':
      default:
        result = failure('unconfigured', backend, '指纹服务未配置（mode=unconfigured）')
    }
    result.backend = backend
    if (loaded?.ok) this.applyTextFusion(config, loaded.entries, text, result)
    if (loaded?.ok) {
      await this.applyTrapSupplement(
        config,
        loaded.entries,
        result,
        text,
        policy,
        undefined,
        options?.trapSupplement !== false,
      )
    }
    result.duration_ms = Math.round(performance.now() - started)
    return result
  }
}
