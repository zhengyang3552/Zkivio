import { onExternalAgentsUpdated } from '../api/externalCliSettings'
import { environmentReadScope, environmentView, subscribeReadScope } from '../api/environmentView'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { chatApi, type DetectedExternalAgent } from './api'
import { useT } from '../components/i18n'
import { modelIncludesEffort, splitLegacyAntigravityModel, type ExternalModelChange } from './externalModelEffort'
import type { AgentRuntimeConfig } from './types'
import type { ExternalAgentModels, ExternalModelServiceTier } from '../api/externalCliSettings'
import { concreteCliModelId } from '../api/cliModelId'
import { matchModelExact } from '../data/modelMatching'

type ExternalModel = DetectedExternalAgent['models'][number]
type ReasoningOption = NonNullable<DetectedExternalAgent['reasoningOptions']>[number]

/** ACP 探测常把思考开关报成 on/off，那不是档位。dsh 的 `off` 是真档位，会跟 high/max 一起出现。 */
const ACP_SWITCH_IDS = ['on', 'off', 'true', 'false', 'enabled', 'disabled']

function isAcpSwitchId(id: string): boolean {
  return ACP_SWITCH_IDS.includes(id.toLowerCase())
}

function isAcpSwitchOnlyList(options: { id: string }[]): boolean {
  return options.length > 0 && options.every((option) => isAcpSwitchId(option.id))
}

// 胶囊只显示模型名尾巴，去掉 provider 前缀（"foo/mimo-v2.5-pro" → "mimo-v2.5-pro"），
// 避免有意义的尾部被截断；下拉列表仍保留完整 id。
function stripProviderPrefix(label: string): string {
  const slash = label.lastIndexOf('/')
  return slash >= 0 ? label.slice(slash + 1) : label
}

// 胶囊隐藏模型名里的括号补充（"kimi (kimi-for-coding)" → "kimi"），下拉列表仍保留完整名。
function stripParenthetical(label: string): string {
  return label.replace(/\s*\([^)]*\)\s*$/, '').trim() || label
}

/** Codex `model/list` used to label efforts `high — Greater reasoning depth…`. Keep the name. */
export function stripEffortDescription(id: string, label: string): string {
  const text = (label || id).trim()
  const sep = ' — '
  const cut = text.indexOf(sep)
  if (cut <= 0) return text
  const head = text.slice(0, cut)
  if (head === id || head.toLowerCase() === id.toLowerCase()) return id
  return text
}

// CLI 常把档位报成小写 id（high / xhigh），与内置档位（High / XHigh）写法统一。
const EFFORT_DISPLAY: Record<string, string> = {
  none: 'None', off: 'Off', minimal: 'Minimal', low: 'Low', medium: 'Medium',
  high: 'High', xhigh: 'XHigh', max: 'Max', ultra: 'Ultra',
}

/** 档位显示名：去掉营销说明；名字就是小写 id 时按内置写法统一大小写，自定义名字原样保留。 */
export function formatEffortLabel(id: string, label: string): string {
  const text = stripEffortDescription(id, label)
  if (text !== id && text.toLowerCase() !== id.toLowerCase()) return text
  return EFFORT_DISPLAY[id.toLowerCase()] ?? (/^[a-z]/.test(text) ? text[0].toUpperCase() + text.slice(1) : text)
}

// Availability is host-wide. Only the model list below depends on the project.
// Share the scan and its update listener until the last consumer leaves.
type AgentScan = { agents: DetectedExternalAgent[]; status: 'loading' | 'ready' | 'failed' }
const emptyScan: AgentScan = { agents: [], status: 'loading' }
const readEmptyScan = () => emptyScan
const noScan = () => () => {}

function createAgentScan(session: number) {
  const owner = environmentView()
  const listeners = new Set<() => void>()
  let snapshot = emptyScan
  let checked = 0
  let requestedAgent: string | null | undefined
  let revision = 0
  let stop: Promise<(() => void) | undefined> | undefined
  const current = () => listeners.size > 0 && session === environmentReadScope() && owner === environmentView()
  function publish(value: AgentScan) {
    snapshot = value
    checked = value.status === 'ready' ? Date.now() : 0
    for (const listener of listeners) listener()
  }
  return {
    session,
    owner,
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener)
      if (!stop) {
        const subscription = onExternalAgentsUpdated(agents => {
          if (!current() || stop !== subscription) return
          revision++
          publish({ agents, status: 'ready' })
        }).catch(() => undefined)
        stop = subscription
      }
      return () => {
        listeners.delete(listener)
        if (listeners.size) return
        revision++
        snapshot = emptyScan
        checked = 0
        void stop?.then(unlisten => unlisten?.())
        stop = undefined
      }
    },
    refresh(force: boolean, conversationId?: string | null, expected?: string | null) {
      if (!current()) return
      // A draft scan can predate installation of the CLI bound to a saved
      // conversation. Recheck a missing agent once, not on every row switch.
      const missing = expected && expected !== requestedAgent && !snapshot.agents.some(agent => agent.id === expected)
      if (!force && snapshot !== emptyScan && (snapshot.status === 'loading' ||
        (!missing && snapshot.status === 'ready' && Date.now() - checked < 15_000))) return
      requestedAgent = expected
      const request = ++revision
      publish({ ...snapshot, status: 'loading' })
      void chatApi.detectExternalAgents(force, conversationId).then(agents => {
        if (current() && revision === request) publish({ agents, status: 'ready' })
      }, () => {
        if (current() && revision === request) publish({ agents: [], status: 'failed' })
      })
    },
  }
}

let activeScan: ReturnType<typeof createAgentScan> | undefined
export function useExternalAgents(conversationId?: string | null, enabled = true, expected?: string | null) {
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  if (activeScan?.session !== session || activeScan.owner !== environmentView()) activeScan = createAgentScan(session)
  const scan = activeScan
  const { agents, status } = useSyncExternalStore(enabled ? scan.subscribe : noScan, enabled ? scan.getSnapshot : readEmptyScan)
  useEffect(() => {
    if (enabled) scan.refresh(false, conversationId, expected)
  }, [conversationId, enabled, expected, scan])
  const availableAgents = useMemo(
    () => agents.filter(agent => agent.available && !agent.disabled),
    [agents],
  )
  return { agents, availableAgents, status, retry: () => scan.refresh(true, conversationId) }
}

export function formatServiceTierLabel(id: string, label?: string | null): string {
  const trimmed = label?.trim()
  if (trimmed) return trimmed
  switch (id.trim().toLowerCase()) {
    case 'priority':
    case 'fast':
      return 'Fast'
    case 'ultrafast':
      return 'Ultrafast'
    default:
      return id
  }
}

export function isUltrafastTier(id: string | null | undefined): boolean {
  return !!id && id.trim().toLowerCase().includes('ultra')
}

export interface ExternalModelCatalog {
  models: ExternalModel[]
  loading: boolean
  initialLoading: boolean
  source: 'probed' | 'fallback'
  probeError: string | null
  /** 胶囊上的模型名。 */
  displayName: string
  /** 列表里视为当前的模型 id。 */
  activeModelId: string | null
  reasoningOptions: ReasoningOption[]
  /** 实际生效的档位：显式选择优先，否则是 CLI 当前配置；都没有为 null（Auto）。 */
  reasoningDisplayId: string | null
  reasoningLabel: string | null
  /** 当前模型可用的全部非默认速度档（如 Fast / Ultrafast）。 */
  serviceTiers: ExternalModelServiceTier[]
  /** 当前激活的速度档；null = 标准速度。 */
  activeServiceTier: ExternalModelServiceTier | null
  fastTier: ExternalModelServiceTier | undefined
  fastOn: boolean
  reload: (force?: boolean) => void
  /** 打开选择器时用：仅在已有真实探测结果时后台刷新。 */
  refreshOnOpen: () => void
  selectModel: (model: ExternalModel) => void
  /** null = 交回 CLI 默认。 */
  selectReasoning: (id: string | null) => void
  /** null = 切回标准速度。 */
  selectServiceTier: (id: string | null) => void
  /** 在 标准 → Fast → Ultrafast → 标准 之间循环切换（单档时在 标准 ↔ Fast 之间切换）。 */
  cycleServiceTier: () => void
  toggleFast: () => void
}

// Never persist CLI configuration. Park confirmed display lists only, and
// verify them on remount before they can resolve a conversation's defaults.
const sessionPreviews = new Map<string, { result: ExternalAgentModels; expires: number }>()
const MENU_RECHECK_MS = 30_000

type CatalogProbe = {
  scope: string
  result: ExternalAgentModels | null
  loading: boolean
  error: string | null
}

const EMPTY_MODELS: ExternalModel[] = []
const EMPTY_REASONING_OPTIONS: ReasoningOption[] = []
const EMPTY_REASONING_BY_MODEL: Record<string, ReasoningOption[]> = {}

/**
 * 外部 CLI 的模型与思考档目录。懒查当前代理（cwd-scoped），用户未显式选择时把 CLI 当前配置
 * 同步回会话。必须常驻挂载：胶囊名字和自动同步都不依赖菜单是否打开。
 */
export function useExternalModelCatalog({
  agentRuntime,
  conversationId,
  projectId,
  readOnly = false,
  onModelChange,
}: {
  agentRuntime: AgentRuntimeConfig
  conversationId?: string | null
  projectId?: string | null
  readOnly?: boolean
  onModelChange: ExternalModelChange
}): ExternalModelCatalog {
  const t = useT()
  const agentId = agentRuntime.kind === 'external' ? agentRuntime.externalAgentId ?? null : null
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const scope = agentId ? JSON.stringify([session, agentId, conversationId ?? null, projectId ?? null, agentRuntime.externalAgentPreset ?? null]) : null
  const lastConfirmed = useRef<{ scope: string; at: number }>()
  const previews = useMemo(() => session > 0 ? sessionPreviews : new Map<string, { result: ExternalAgentModels; expires: number }>(), [session])
  const preview = scope ? previews.get(scope) : undefined
  const cachedResult = preview && preview.expires > Date.now() ? preview.result : null
  const [probe, setProbe] = useState<CatalogProbe | null>(null)
  const activeProbe = probe?.scope === scope ? probe : null
  const result = activeProbe?.result ?? cachedResult
  const models = result?.models ?? EMPTY_MODELS
  const reasoningOptions = result?.reasoningOptions ?? EMPTY_REASONING_OPTIONS
  const reasoningByModel = result?.reasoningByModel ?? EMPTY_REASONING_BY_MODEL
  const loading = !!scope && !readOnly && (activeProbe?.loading ?? true)
  const probeError = activeProbe?.error ?? result?.probeError ?? null
  const source = activeProbe?.error != null ? 'fallback' : result?.source ?? 'probed'
  const modelsReqIdRef = useRef(0)
  const modelSelectionRef = useRef(0)
  const runtimeRef = useRef(agentRuntime)
  const onModelChangeRef = useRef(onModelChange)
  useLayoutEffect(() => {
    runtimeRef.current = agentRuntime
    onModelChangeRef.current = onModelChange
  }, [agentRuntime, onModelChange])

  const loadModels = useCallback(
    (force?: boolean) => {
      if (!agentId || !scope || readOnly) return
      const reqId = ++modelsReqIdRef.current
      const selection = modelSelectionRef.current
      const remembered = previews.get(scope)
      const saved = remembered && remembered.expires > Date.now() ? remembered.result : null
      setProbe((prev) => ({ scope, result: prev?.scope === scope ? prev.result : saved, loading: true, error: null }))
      const applyResult = (result: ExternalAgentModels) => {
        if (modelsReqIdRef.current !== reqId || environmentReadScope() !== session) return
        if (!result.refreshing) {
          previews.delete(scope)
          if (result.models.length && result.source === 'probed') {
            lastConfirmed.current = { scope, at: Date.now() }
            previews.set(scope, { result: { ...result, refreshing: true }, expires: Date.now() + 300_000 })
            if (previews.size > 16) previews.delete(previews.keys().next().value!)
          }
        }
        setProbe({ scope, result, loading: !!result.refreshing, error: null })
        // A saved catalog may be displayed, but cannot change the conversation's configuration.
        if (result.refreshing || result.source === 'fallback' || selection !== modelSelectionRef.current) return
        // 自动同步 CLI 当前配置：仅当用户未显式选择（externalModel 空 / 'default'）时。
        const rt = runtimeRef.current
        const explicitModel = !!concreteCliModelId(rt.externalModel)
        const effectiveModel = explicitModel ? rt.externalModel : result.currentModel
        const effectiveLabel = result.models.find((m) => m.id === effectiveModel)?.label
        if (explicitModel && splitLegacyAntigravityModel(agentId, rt.externalModel, result.models, result.reasoningByModel)) {
          return
        }
        if (modelIncludesEffort(agentId, effectiveModel, effectiveLabel)) {
          const nextModel = explicitModel ? rt.externalModel! : result.models.some((m) => m.id === effectiveModel)
            ? effectiveModel! : rt.externalModel ?? 'default'
          if (nextModel !== (rt.externalModel ?? 'default') || rt.externalReasoning != null) {
            onModelChangeRef.current(nextModel, null, undefined, 'catalog')
          }
          return
        }
        if (explicitModel) return
        const cur = result.currentModel
        // 当前模型是列表里可选的真实 id（grok / codex）才回填 externalModel；claude 的 resolved
        // model 不在别名目录里，不回填（发送仍走 CLI 默认），仅由显示层展示其名字。
        const selectable = !!cur && result.models.some((m) => m.id === cur)
        const nextModel = selectable ? (cur as string) : rt.externalModel ?? 'default'
        const explicitReasoning = !!rt.externalReasoning && rt.externalReasoning !== 'default'
        // 回填当前档位：只认「确实在该模型档位列表里」的值（真相源是 reasoningByModel / reasoningOptions）。
        const probedReasoning = result.currentReasoning
        const activeOpts = cur && Object.prototype.hasOwnProperty.call(result.reasoningByModel ?? {}, cur)
          ? result.reasoningByModel[cur] ?? EMPTY_REASONING_OPTIONS
          : result.reasoningOptions
        const saneReasoning = probedReasoning && activeOpts.some((o) => o.id === probedReasoning)
          ? probedReasoning
          : null
        const nextReasoning = !explicitReasoning && saneReasoning ? saneReasoning : rt.externalReasoning ?? null
        if (nextModel !== (rt.externalModel ?? 'default') || nextReasoning !== (rt.externalReasoning ?? null)) {
          onModelChangeRef.current(nextModel, nextReasoning, rt.externalServiceTier ?? undefined, 'catalog')
        }
      }
      return chatApi
        .detectExternalAgentModels(agentId, projectId ? { projectId } : conversationId, force, saved ? undefined : applyResult)
        .then(applyResult)
        .catch((error: unknown) => {
          if (modelsReqIdRef.current !== reqId) return
          setProbe((prev) => ({
            scope, result: prev?.scope === scope ? prev.result : null, loading: false,
            error: error instanceof Error ? error.message : String(error),
          }))
        })
    },
    [agentId, conversationId, projectId, readOnly, scope, session, previews],
  )

  useLayoutEffect(() => {
    void loadModels()
    const pendingRequests = modelsReqIdRef
    return () => { pendingRequests.current++ }
  }, [loadModels])

  const explicitModelId = concreteCliModelId(agentRuntime.externalModel)
  const legacySplit = splitLegacyAntigravityModel(agentId, explicitModelId, models, reasoningByModel)
  const activeModelId = legacySplit?.model ?? explicitModelId ?? result?.currentModel ?? null
  const selectedModel = models.find(model => model.id === activeModelId)
  const effortInModel = !legacySplit && modelIncludesEffort(agentId, activeModelId, selectedModel?.label)

  // 当前展示用的 effort 列表：优先按所选/当前模型从 reasoningByModel 取（kimi 按模型变档）。
  const activeReasoningOptions = useMemo(() => {
    if (effortInModel) return EMPTY_REASONING_OPTIONS
    if (activeModelId && Object.prototype.hasOwnProperty.call(reasoningByModel, activeModelId)) {
      return reasoningByModel[activeModelId] ?? EMPTY_REASONING_OPTIONS
    }
    // 整表都是 ACP 开关才藏档位。不要从混有 high/max 的表里单独抠掉 off——dsh 的 off 是真档位。
    if (isAcpSwitchOnlyList(reasoningOptions)) return EMPTY_REASONING_OPTIONS
    return reasoningOptions
  }, [activeModelId, effortInModel, reasoningByModel, reasoningOptions])

  const serviceTiers = useMemo(() => {
    const raw = selectedModel?.capabilities?.serviceTiers ?? []
    const seen = new Set<string>()
    const out: ExternalModelServiceTier[] = []
    for (const tier of raw) {
      if (!tier.id || tier.id === 'default' || seen.has(tier.id)) continue
      seen.add(tier.id)
      out.push(tier)
    }
    return out
  }, [selectedModel])
  const explicitServiceTier = agentRuntime.externalServiceTier && agentRuntime.externalServiceTier !== 'default'
    ? agentRuntime.externalServiceTier
    : null
  const matchedServiceTier = explicitServiceTier
    ? serviceTiers.find(tier => tier.id === explicitServiceTier) ?? null
    : null
  const fastTier = serviceTiers[0]

  const reasoningValue = agentRuntime.externalReasoning
  const explicitReasoning = legacySplit?.reasoning
    ?? (reasoningValue && reasoningValue.toLowerCase() !== 'default' ? reasoningValue : null)
  const effortId = explicitReasoning ?? result?.currentReasoning ?? 'default'
  const effortOption = activeReasoningOptions.find((option) => option.id === effortId)
  const reasoningDisplayId = effortId !== 'default' ? effortOption?.id ?? null : null
  const resolved = source === 'probed' && !!result && !result.refreshing
  const activeServiceTier = useMemo<ExternalModelServiceTier | null>(() => (
    matchedServiceTier
      ?? (!resolved && explicitServiceTier
        ? { id: explicitServiceTier, label: formatServiceTierLabel(explicitServiceTier) }
        : null)
  ), [explicitServiceTier, matchedServiceTier, resolved])
  const fastOn = activeServiceTier !== null
  const pendingEffort = !resolved && explicitReasoning && !effortInModel
    && (!isAcpSwitchId(explicitReasoning) || (agentId === 'dsh' && explicitReasoning === 'off'))
  const effortLabel = effortOption
    ? formatEffortLabel(effortOption.id, effortOption.label)
    : pendingEffort ? formatEffortLabel(effortId, effortId)
      : activeReasoningOptions.length ? (isAcpSwitchId(effortId) ? 'Auto' : effortId) : null
  const reasoningLabel = effortLabel?.toLowerCase() === 'default' ? 'Auto' : effortLabel

  const catalogModelLabel = selectedModel?.label
  const modelLabel = activeModelId && (
    catalogModelLabel && (resolved || catalogModelLabel !== activeModelId)
      ? catalogModelLabel
      : matchModelExact(activeModelId)?.displayName ?? activeModelId
  )
  const displayName = modelLabel
    ? agentId === 'antigravity' ? modelLabel : stripProviderPrefix(stripParenthetical(modelLabel))
    : loading && models.length === 0 ? t.chatRuntimeFetching : t.chatSelectModel

  const refreshOnOpen = useCallback(() => {
    const last = lastConfirmed.current
    if (last && last.scope === scope && Date.now() - last.at < MENU_RECHECK_MS) return
    if (!loading && source === 'probed') void loadModels()
  }, [loadModels, loading, source, scope])

  const selectModel = useCallback((model: ExternalModel) => {
    // 换模型时 effort 可能变（kimi K3 有 low/high/max，K2.7 无）。旧值不在新列表里 → 清掉或落到 high。
    const efforts = reasoningByModel[model.id]
    const cur = agentRuntime.externalReasoning
    const curOk = !!cur && cur !== 'default' && (!efforts || efforts.some((o) => o.id === cur))
    let nextReasoning: string | null = curOk ? (cur as string) : null
    if (!curOk && efforts && efforts.length > 0) {
      nextReasoning = efforts.find((o) => o.id === 'high')?.id ?? efforts[0]?.id ?? null
    }
    if (efforts && efforts.length === 0) nextReasoning = null
    if (modelIncludesEffort(agentId, model.id, model.label)) nextReasoning = null
    modelSelectionRef.current++
    onModelChange(model.id, nextReasoning)
  }, [agentId, agentRuntime.externalReasoning, onModelChange, reasoningByModel])

  const selectReasoning = useCallback((id: string | null) => {
    modelSelectionRef.current++
    onModelChange(legacySplit?.model ?? agentRuntime.externalModel ?? 'default', id)
  }, [agentRuntime.externalModel, legacySplit?.model, onModelChange])

  const selectServiceTier = useCallback((id: string | null) => {
    const next = id && id !== 'default' ? id : null
    if (next === (agentRuntime.externalServiceTier ?? null)) return
    modelSelectionRef.current++
    onModelChange(agentRuntime.externalModel ?? 'default', undefined, next)
  }, [agentRuntime.externalModel, agentRuntime.externalServiceTier, onModelChange])

  const cycleServiceTier = useCallback(() => {
    if (serviceTiers.length === 0) return
    const currentIndex = activeServiceTier
      ? serviceTiers.findIndex((tier) => tier.id === activeServiceTier.id)
      : -1
    const nextTier = currentIndex + 1 < serviceTiers.length ? serviceTiers[currentIndex + 1] : null
    selectServiceTier(nextTier ? nextTier.id : null)
  }, [activeServiceTier, selectServiceTier, serviceTiers])

  const toggleFast = useCallback(() => {
    if (!fastTier) return
    selectServiceTier(fastOn ? null : fastTier.id)
  }, [fastOn, fastTier, selectServiceTier])

  return {
    models,
    loading,
    initialLoading: loading && models.length === 0,
    source,
    probeError,
    displayName,
    activeModelId,
    reasoningOptions: activeReasoningOptions,
    reasoningDisplayId,
    reasoningLabel,
    serviceTiers,
    activeServiceTier,
    fastTier,
    fastOn,
    reload: loadModels,
    refreshOnOpen,
    selectModel,
    selectReasoning,
    selectServiceTier,
    cycleServiceTier,
    toggleFast,
  }
}
