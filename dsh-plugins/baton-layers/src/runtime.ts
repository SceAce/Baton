import { loadAppConfig, type LoadedAppConfig } from './config.ts'
import { DialogueService } from './dialogue.ts'
import { FingerprintService } from './fingerprint/index.ts'
import { ModelRouter } from './llm.ts'
import { ObserverHub } from './observer.ts'
import { SearchService } from './search.ts'
import { EmbeddingServiceSupervisor } from './service.ts'
import { ToolManager } from './tools.ts'
import type { AppConfig } from './types.ts'
import { join } from 'node:path'

export interface PluginRuntime {
  loaded: LoadedAppConfig
  config: AppConfig
  router: ModelRouter
  fingerprint: FingerprintService
  dialogue: DialogueService
  search: SearchService
  tools: ToolManager
  observer: ObserverHub
  embeddingService: EmbeddingServiceSupervisor
}

function createDialogueService(config: AppConfig, router: ModelRouter): DialogueService {
  // Match Baton AppState: use the unified router only when both dialogue roles
  // resolve; otherwise fall back to legacy [dialogue] base_url/models fields.
  try {
    router.resolveRole('dialogue_organizer')
    router.resolveRole('dialogue_reasoning')
    return new DialogueService(config.dialogue, router, false)
  } catch {
    return new DialogueService(config.dialogue)
  }
}

export function createRuntime(configDir?: string, supervisor?: EmbeddingServiceSupervisor): PluginRuntime {
  const loaded = loadAppConfig(configDir)
  const config = loaded.config
  const router = new ModelRouter(config)
  return {
    loaded,
    config,
    router,
    fingerprint: new FingerprintService(config.fingerprint, router),
    dialogue: createDialogueService(config, router),
    search: new SearchService(config.search),
    tools: ToolManager.fromConfigDir(loaded.configDir),
    observer: new ObserverHub(join(loaded.configDir, 'observer')),
    embeddingService: supervisor ?? new EmbeddingServiceSupervisor(),
  }
}

export interface RuntimeHolder {
  runtime: PluginRuntime
  configDir: string
}

export function createRuntimeHolder(configDirInput?: string): RuntimeHolder {
  const runtime = createRuntime(configDirInput)
  return { runtime, configDir: runtime.loaded.configDir }
}

export function reloadRuntime(holder: RuntimeHolder): void {
  // Reuse the existing supervisor so a process started from the panel stays
  // attached to the holder after a config save; only the rest is rebuilt.
  holder.runtime = createRuntime(holder.configDir, holder.runtime.embeddingService)
}
