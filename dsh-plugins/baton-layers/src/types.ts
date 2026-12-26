/** Shared Baton-layer data contracts (camelCase kept for TS ergonomics). */

export type ModuleStatus = 'ok' | 'no_match' | 'unconfigured' | 'timeout' | 'error'

export interface ModelUsage {
  provider?: string | null
  model?: string | null
  role?: string | null
  prompt_tokens?: number | null
  completion_tokens?: number | null
  cost_usd?: number
  calls?: number
  latency_ms?: number
}

export interface SharePolicy {
  private_markers: string[]
  allow_target: boolean
}

export interface FingerprintIdentity {
  catalog_id: string
  kb_id: string
  revision: number
  content_sha256: string
  release_id: string
}

export interface FingerprintCandidate {
  kb_id: string
  title: string
  score: number
  source: string
  excerpt: string
  /** Actionable card details (v2 schema; omitted when the KB entry has none). */
  when?: string
  highlights?: string[]
  steps?: string[]
  verify?: string[]
  pitfalls?: string[]
  negative_result_checks?: string[]
  commands?: string[]
  trap_tags?: string[]
  difficulty?: string
  tech_kind?: string
  evidence_wp?: string[]
  review_status?: string
  material_version_id?: string
  matched_fields: string[]
  kb_ref?: FingerprintIdentity
}

export interface FingerprintResult {
  status: ModuleStatus
  candidates: FingerprintCandidate[]
  backend: string
  error?: string
  duration_ms: number
  usage?: ModelUsage
  external_calls: number
  /**
   * Trap cards (`tech_kind === 'trap'`) found by an evidence→symptom
   * supplement retrieval. Absent when the supplement was not attempted (main
   * failure, disabled, already symptom-shaped, or the primary candidates
   * already contain a trap card). The primary `candidates` ranking is never
   * reordered, filtered, or extended by this field.
   */
  trap_candidates?: FingerprintCandidate[]
  /**
   * Domain symptom query suggestion (`trap_query`) the caller/model can reuse
   * as the next free-text query. Set whenever the query carried usable domain
   * evidence and the primary retrieval did not fail.
   */
  trap_query?: string
}

export interface ProbeLike {
  filename?: string
  extension?: string | null
  mime?: string
  kind?: string
  elf?: {
    class?: string
    endianness?: string
    elf_type?: string
    machine?: string
    entry?: number
    stripped?: boolean | null
  } | null
  archive?: {
    format?: string
    entry_count?: number
    truncated?: boolean
    encrypted?: boolean | null
    entries?: Array<{ name?: string }>
  } | null
  pdf?: { header?: string; encrypted?: boolean | null; page_count?: number | null } | null
  image?: { format?: string; width?: number | null; height?: number | null } | null
  text?: {
    line_count?: number
    char_count?: number
    word_count?: number
  } | null
  encoding?: string | null
  utf8?: boolean
  printable_ratio?: number
  unknown_fields?: string[]
  notes?: string[]
}

export interface FingerprintInput {
  problem_id?: string
  material_id?: string
  filename: string
  sha256?: string
  kind?: string
  size?: number
  probe?: ProbeLike
  local_text?: string | null
  share_allowed?: boolean
  /** Free-form clue text (mid-solve evidence, hypothesis, technique name). */
  text?: string
}

export interface KbLoadStatus {
  state: 'not_loaded' | 'legacy_file' | 'legacy_embedded' | 'release' | 'error'
  configured_path: string
  actual_path?: string
  catalog_id?: string
  release_id?: string
  policy_version?: string
  entries?: number
  kb_sha256?: string
  external_share_allowed: boolean
  revoked_count: number
  error?: string
  loaded_at?: string
  expected: { kb_path: string; kb_share_allowed: boolean }
}

export interface KbReferenceView {
  problem_id?: string
  ref_id: string
  catalog_id: string
  kb_id: string
  kb_revision: number
  content_sha256: string
  release_id: string
  relation: string
  applicability: string
  reason?: string
  project_revision?: number
  fingerprint_id?: string
  run_id?: string
  record_type: string
  display_excerpt_sha256?: string
  truncated?: boolean
  legacy_unresolved?: boolean
  display_excerpt?: string
  created_at?: string
}

export interface KbReferenceContent {
  title?: string
  summary?: string
  excerpt?: string
  source?: string
  keywords: string[]
}

export interface KbReferenceResolution {
  ref_id: string
  status: 'available' | 'excerpt_only' | 'legacy_unresolved' | 'missing' | 'withdrawn' | 'forbidden'
  kb_id?: string
  release_id?: string
  revision?: number
  content?: KbReferenceContent
  note?: string
}

export interface DialogueSuggestion {
  text: string
  rationale: string
  evidence_refs: string[]
}

export interface DialogueStep {
  name: string
  status: ModuleStatus
  model?: string
  error?: string
  duration_ms: number
  output_chars?: number
  usage?: ModelUsage
}

export interface DialogueOutcome {
  status: ModuleStatus
  suggestions: DialogueSuggestion[]
  steps: DialogueStep[]
  summary?: string
  error?: string
  duration_ms: number
}

export interface DialogueRequest {
  problem_id?: string
  question: string
  context: string
  share?: SharePolicy
}

export type FingerprintMode = 'local' | 'embedding' | 'local_model' | 'unconfigured'

/** Per-call options for FingerprintService.matchText / matchMaterial. */
export interface FingerprintMatchOptions {
  /**
   * Run the evidence→symptom trap supplement for this call (default true).
   * Pass false for latency-sensitive internal callers (e.g. auto fingerprint)
   * to keep the legacy single-call shape and omit trap_query/trap_candidates.
   */
  trapSupplement?: boolean
}

export interface FingerprintConfig {
  mode: FingerprintMode
  base_url?: string
  api_key?: string
  api_key_env?: string
  model?: string
  timeout_secs: number
  /** Plugin config directory; relative kb/index paths resolve against it. */
  base_dir?: string
  kb_path: string
  index_path?: string
  min_score: number
  max_candidates: number
  fusion: boolean
  kb_share_allowed: boolean
  /**
   * Run one evidence→symptom trap supplement retrieval after a successful
   * primary match (default true). Set false to keep the legacy single call.
   */
  trap_supplement?: boolean
  /** Time budget in ms for the single supplement call (default capped at 8s). */
  trap_timeout_ms?: number
}

export interface ProviderConfig {
  kind: string
  base_url: string
  api_key?: string
  api_key_env?: string
  timeout_secs: number
}

export interface ModelConfig {
  provider: string
  model: string
  temperature: number
  max_tokens?: number
  context_length?: number
  reasoning_effort?: string
  input_cost_per_1k: number
  output_cost_per_1k: number
  timeout_secs: number
}

export interface PoolConfig {
  members: string[]
}

export interface RoleConfig {
  workflow_main?: string
  exploration?: string
  dialogue_organizer?: string
  dialogue_reasoning?: string
  embedding?: string
}

export interface DialogueConfig {
  base_url?: string
  api_key?: string
  api_key_env?: string
  small_model?: string
  reasoning_model?: string
  timeout_secs: number
}

export type SearchProvider =
  | 'searxng'
  | 'tavily'
  | 'brave'
  | 'duckduckgo'
  | 'deepseek'

export interface SearchConfig {
  provider?: SearchProvider
  base_url?: string
  api_key?: string
  api_key_env?: string
  timeout_secs: number
  max_results: number
  count: number
  need_content: boolean
  /** Strip current-event/season noise and filler before searching. */
  rewrite_query: boolean
  /** Brand names treated as current-event noise (e.g. DASCTF). */
  event_terms: string[]
  ori_question?: string
  localization?: string
}

export interface SearchSource {
  title: string
  url: string
}

export interface SearchResult {
  title: string
  url: string
  summary: string
  sources: SearchSource[]
  site_name?: string
  date?: string
  score?: number
}

export interface SearchOutcome {
  status: ModuleStatus
  results: SearchResult[]
  provider: string
  /** Query actually sent to the provider (after sanitization + rewrite). */
  query?: string
  /** Whether query cleanup changed the sanitized query. */
  query_changed?: boolean
  /** Why the query changed (e.g. removed_noise / compressed_to_budget). */
  query_notes?: string[]
  error?: string
  duration_ms: number
  usage?: ModelUsage
  external_calls: number
}

export interface SearchRequest {
  query: string
  share?: SharePolicy
}

export interface EmbeddingServiceConfig {
  enabled: boolean
  auto_start: boolean
  python_path?: string
  script_path?: string
  host: string
  port: number
  extra_args: string[]
  start_timeout_secs: number
}

/** Guidance injected into DSH's system prompt so the model routes to Baton layers. */
export interface GuidanceConfig {
  /** Inject the guidance section at all. */
  enabled: boolean
  /** Extra sentence appended after the built-in routing rules. */
  extra?: string
}

export interface AppConfig {
  providers: Record<string, ProviderConfig>
  models: Record<string, ModelConfig>
  pools: Record<string, PoolConfig>
  roles: RoleConfig
  fingerprint: FingerprintConfig
  dialogue: DialogueConfig
  search: SearchConfig
  embedding_service: EmbeddingServiceConfig
  guidance: GuidanceConfig
}
