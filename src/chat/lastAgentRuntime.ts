import { desktopProjectModels } from './projectDevelopment'
import type { ChatConfig } from '../api/tauri'
import { getSettingsCached } from '../api/settingsCache'
import { isRemoteWebSession } from '../api/remoteBridge'
import { environmentView, executionPreferenceKey } from '../api/environmentView'
import { concreteCliModelId } from '../api/cliModelId'
import {
  BUILTIN_AGENT_RUNTIME,
  CHAT_AGENT_RUNTIME,
  chatApi,
  type AgentRuntimeConfig,
} from './api'

/**
 * 记住顶栏最后一次选的运行时（外部 CLI / 模型 / 思考档），作为欢迎页和新对话草稿。
 * 桌面端保留原有偏好，并将模型选择写入本机设置供远程对话读取。
 *
 * `byAgent` 按代理各记一份。切走再切回时 RuntimePicker 会发 default，
 * 没有这张表就会把上次的模型和思考档清成 Auto。
 */
export const LAST_AGENT_RUNTIME_KEY = 'kivio.chat.lastAgentRuntime'

export type ExternalRuntimeSnapshot = {
  externalModel: string
  externalReasoning: string | null
  externalServiceTier?: string | null
  externalSandbox: string | null
  externalAgentPreset: string | null
}

function asNonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value : null
}

function reusableReasoning(agentId: string, reasoning: string | null): string | null {
  // Codex `persistent` mode runs long-lived loops and should be picked explicitly per conversation.
  if (agentId === 'codex' && reasoning?.trim().toLowerCase() === 'persistent') {
    return null
  }
  return reasoning
}

function snapshotFromRuntime(runtime: AgentRuntimeConfig): ExternalRuntimeSnapshot | null {
  if (runtime.kind !== 'external' || !runtime.externalAgentId) return null
  return {
    externalModel: runtime.externalModel ?? 'default',
    externalReasoning: reusableReasoning(runtime.externalAgentId, runtime.externalReasoning ?? null),
    ...(runtime.externalServiceTier ? { externalServiceTier: runtime.externalServiceTier } : {}),
    externalSandbox: runtime.externalSandbox ?? null,
    externalAgentPreset: runtime.externalAgentPreset ?? null,
  }
}

function parseSnapshot(raw: unknown, agentId = ''): ExternalRuntimeSnapshot | null {
  if (!raw || typeof raw !== 'object') return null
  const value = raw as Record<string, unknown>
  return {
    externalModel: concreteCliModelId(asNonEmptyString(value.externalModel)) ?? 'default',
    externalReasoning: reusableReasoning(agentId, asNonEmptyString(value.externalReasoning)),
    ...(asNonEmptyString(value.externalServiceTier) ? { externalServiceTier: asNonEmptyString(value.externalServiceTier) } : {}),
    externalSandbox: asNonEmptyString(value.externalSandbox),
    externalAgentPreset: asNonEmptyString(value.externalAgentPreset),
  }
}

export function parseLastAgentRuntime(raw: unknown): AgentRuntimeConfig | null {
  if (!raw || typeof raw !== 'object') return null
  const value = raw as Record<string, unknown>
  if (value.kind === 'builtin') return { ...BUILTIN_AGENT_RUNTIME }
  if (value.kind === 'chat') return { ...CHAT_AGENT_RUNTIME }
  if (value.kind !== 'external') return null
  const agentId = asNonEmptyString(value.externalAgentId)
  if (!agentId) return null
  const snap = parseSnapshot(value, agentId)
  if (!snap) return null
  return {
    kind: 'external',
    externalAgentId: agentId,
    ...snap,
  }
}

/** 从已解析的偏好里取出某个外部代理上次的模型/思考档。旧数据没有 `byAgent` 时回落到 `last`。 */
export function lastRuntimeForAgentFromStore(
  raw: unknown,
  agentId: string,
): ExternalRuntimeSnapshot | null {
  if (!raw || typeof raw !== 'object' || !agentId) return null
  const value = raw as Record<string, unknown>
  const byAgent = value.byAgent
  if (byAgent && typeof byAgent === 'object') {
    const snap = parseSnapshot((byAgent as Record<string, unknown>)[agentId], agentId)
    if (snap) return snap
  }
  const last = parseLastAgentRuntime(raw)
  if (last?.kind === 'external' && last.externalAgentId === agentId) {
    return snapshotFromRuntime(last)
  }
  return null
}

function readStoreRaw(): unknown {
  const raw = window.localStorage.getItem(executionPreferenceKey(LAST_AGENT_RUNTIME_KEY))
  if (!raw) return null
  return JSON.parse(raw)
}

export function loadLastAgentRuntime(): AgentRuntimeConfig | null {
  try {
    return parseLastAgentRuntime(readStoreRaw())
  } catch {
    return null
  }
}

export function loadLastRuntimeForAgent(agentId: string): ExternalRuntimeSnapshot | null {
  try {
    return lastRuntimeForAgentFromStore(readStoreRaw(), agentId)
  } catch {
    return null
  }
}

export function usesDesktopChoices() {
  return environmentView().primaryLocal && !isRemoteWebSession()
}

// Share only parsed picker fields. Bot defaults, commands and project paths stay separate.
export function desktopComposerDefaults(thinkingLevel: string | null): NonNullable<ChatConfig['composerDefaults']> {
  const runtime = loadLastAgentRuntime()
  const byAgent: Record<string, AgentRuntimeConfig> = {}
  try {
    const raw = readStoreRaw() as { byAgent?: Record<string, unknown> } | null
    for (const [id, value] of Object.entries(raw?.byAgent ?? {})) {
      const parsed = parseSnapshot(value, id)
      if (parsed) byAgent[id] = { kind: 'external', externalAgentId: id, ...parsed }
    }
  } catch { /* Older clients may have no per-agent history. */ }
  return { runtime, byAgent, thinkingLevel, projects: desktopProjectModels(environmentView()) }
}

export function sameComposerDefaults(saved: ChatConfig['composerDefaults'], next: NonNullable<ChatConfig['composerDefaults']>) {
  if (!saved || saved.thinkingLevel !== next.thinkingLevel) return false
  // Rust serializes optional fields as null and map entries in arbitrary order.
  const same = (a: unknown, b: unknown) =>
    JSON.stringify(parseLastAgentRuntime(a)) === JSON.stringify(parseLastAgentRuntime(b))
  const projects = Object.entries(next.projects ?? {})
  return projects.length === Object.keys(saved.projects ?? {}).length
    && projects.every(([id, choice]) => {
      const prior = saved.projects?.[id]
      return prior && same(prior.agentRuntime, choice.agentRuntime) && prior.providerId === choice.providerId
        && prior.model === choice.model && prior.thinkingLevel === choice.thinkingLevel
    })
    && same(saved.runtime, next.runtime)
    && Object.keys(saved.byAgent).length === Object.keys(next.byAgent).length
    && Object.entries(next.byAgent).every(([id, runtime]) => same(saved.byAgent[id], runtime))
}

export function hostRuntime(chat?: ChatConfig): AgentRuntimeConfig {
  return parseLastAgentRuntime(chat?.composerDefaults?.runtime)
    ?? parseLastAgentRuntime(chat?.defaultAgentRuntime)
    ?? BUILTIN_AGENT_RUNTIME
}

/** With no saved choice, select a model from the CLI's current catalog before committing the runtime. */
export async function initialExternalRuntime(
  agentId: string, target?: string | { projectId: string } | null,
): Promise<AgentRuntimeConfig> {
  const owner = environmentView()
  let snap: ExternalRuntimeSnapshot | null
  if (usesDesktopChoices()) {
    snap = loadLastRuntimeForAgent(agentId)
  } else {
    const settings = await getSettingsCached().catch(() => null)
    const defaults = settings?.chat?.composerDefaults
    snap = lastRuntimeForAgentFromStore({ ...hostRuntime(settings?.chat), byAgent: defaults?.byAgent }, agentId)
  }
  const runtime: AgentRuntimeConfig = {
    kind: 'external',
    externalAgentId: agentId,
    externalModel: 'default',
    externalReasoning: null,
    externalSandbox: null,
    externalAgentPreset: null,
    ...snap,
  }
  if (owner !== environmentView() || snap || (agentId !== 'codex' && agentId !== 'claude')) return runtime
  try {
    const catalog = await chatApi.detectExternalAgentModels(agentId, target)
    if (catalog.source === 'probed' && catalog.initialModel) {
      return { ...runtime, externalModel: catalog.initialModel }
    }
  } catch {
    // Discovery can fail while the CLI itself remains usable with its native default.
  }
  return runtime
}

export function saveLastAgentRuntime(runtime: AgentRuntimeConfig): void {
  try {
    const last = parseLastAgentRuntime(runtime)
    if (!last) return
    let byAgent: Record<string, ExternalRuntimeSnapshot> = {}
    try {
      const prev = readStoreRaw()
      if (prev && typeof prev === 'object') {
        const rawMap = (prev as Record<string, unknown>).byAgent
        if (rawMap && typeof rawMap === 'object') {
          for (const [id, snap] of Object.entries(rawMap as Record<string, unknown>)) {
            const parsed = parseSnapshot(snap, id)
            if (id && parsed) byAgent[id] = parsed
          }
        }
        const prevLast = parseLastAgentRuntime(prev)
        const prevSnap = prevLast ? snapshotFromRuntime(prevLast) : null
        if (prevLast?.kind === 'external' && prevLast.externalAgentId && prevSnap) {
          byAgent = { [prevLast.externalAgentId]: prevSnap, ...byAgent }
        }
      }
    } catch {
      byAgent = {}
    }
    const snap = snapshotFromRuntime(last)
    if (last.kind === 'external' && last.externalAgentId && snap) {
      byAgent[last.externalAgentId] = snap
    }
    window.localStorage.setItem(executionPreferenceKey(LAST_AGENT_RUNTIME_KEY), JSON.stringify({ ...last, byAgent }))
  } catch {
    /* ignore */
  }
}
