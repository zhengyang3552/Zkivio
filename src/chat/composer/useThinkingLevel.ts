import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { peekSettingsSnapshot, subscribeSettingsSnapshot } from '../../api/settingsCache'
import { environmentReadScope, environmentView, subscribeReadScope } from '../../api/environmentView'
import { api, type ThinkingCapabilities } from '../../api/tauri'
import { useModelDatabase } from '../../data/useModelDatabase'
import type { ThinkingLevel } from '../types'

// 固定项 + 各等级标签（英文，跨语言更通用）。具体显示哪些等级由后端按模型库决定。
const LABELS: Record<string, string> = {
  off: 'Off',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  xhigh: 'XHigh',
  max: 'Max',
}
// 未显式选等级时的默认档（与后端 resolve_thinking 保持一致）。
const DEFAULT_LEVEL: ThinkingLevel = 'high'
// 未取到模型能力时的安全兜底（全模型通用子集）。
const FALLBACK_LEVELS = ['low', 'medium', 'high']

// Provider overrides can change the supported levels even when the model ID is unchanged.
function hostVersion() {
  const version = peekSettingsSnapshot()?.version
  return version ? JSON.stringify([version.epoch, version.revision]) : null
}

const pending = new Map<string, Promise<ThinkingCapabilities>>()
const resolvedCapabilities = new Map<string, ThinkingCapabilities>()
const MAX_RESOLVED_CAPABILITIES = 64

function rememberCapabilities(key: string, capabilities: ThinkingCapabilities) {
  resolvedCapabilities.delete(key)
  resolvedCapabilities.set(key, capabilities)
  if (resolvedCapabilities.size > MAX_RESOLVED_CAPABILITIES) {
    resolvedCapabilities.delete(resolvedCapabilities.keys().next().value!)
  }
}

function readCapabilities(key: string, model: string, provider: string, cacheable: boolean) {
  if (cacheable) {
    const cached = resolvedCapabilities.get(key)
    if (cached) return Promise.resolve(cached)
  }
  const request = pending.get(key)
  if (request) return request
  const next = api.thinkingCapabilitiesForModel(model, provider)
    .then((capabilities) => {
      if (cacheable) rememberCapabilities(key, capabilities)
      return capabilities
    })
    .finally(() => pending.delete(key))
  pending.set(key, next)
  return next
}

export interface ThinkingLevelOption {
  value: ThinkingLevel
  label: string
  disabled: boolean
}

export interface ThinkingLevelState {
  /** 当前模型没有可调的思考档位：不显示控件。 */
  hidden: boolean
  /** 能力尚未加载：控件只读，避免用旧档位回写。 */
  loaded: boolean
  effective: ThinkingLevel
  effectiveLabel: string
  options: ThinkingLevelOption[]
  notice: string | null
}

/**
 * 内置运行时的思考档位：按模型能力列出可选档，并把不在列表里的旧档收敛后落盘。
 * `enabled=false`（外部 CLI）时不查能力、不回写。收敛必须常驻，不能只在菜单打开时运行。
 */
export function useThinkingLevel({
  enabled,
  value,
  currentProviderId,
  currentModel,
  onChange,
  coerceUnavailable = false,
  lang,
}: {
  enabled: boolean
  value: ThinkingLevel | null
  currentProviderId: string
  currentModel: string
  onChange?: (level: ThinkingLevel) => void
  coerceUnavailable?: boolean
  lang: 'zh' | 'en'
}): ThinkingLevelState {
  const { revision } = useModelDatabase()
  const session = useSyncExternalStore(subscribeReadScope, environmentReadScope)
  const version = useSyncExternalStore(subscribeSettingsSnapshot, hostVersion)
  const view = environmentView()
  const cacheable = session > 0 || version !== null
  const capabilityKey = cacheable
    ? JSON.stringify([session, view.environmentId, version, currentProviderId, currentModel, revision])
    : JSON.stringify([session, view.revision, version, currentProviderId, currentModel, revision])
  const [snapshot, setSnapshot] = useState<{ key: string; capabilities: ThinkingCapabilities } | null>(null)
  // Drop the previous answer even if the intermediate model never replies (A → B → A).
  if (snapshot && (!enabled || snapshot.key !== capabilityKey)) setSnapshot(null)
  const warmCapabilities = enabled && cacheable && currentModel ? resolvedCapabilities.get(capabilityKey) : undefined
  const cachedCapabilities = enabled
    ? (snapshot?.key === capabilityKey ? snapshot.capabilities : warmCapabilities)
    : undefined
  const loaded = cachedCapabilities !== undefined
  const { levels, offMode } = cachedCapabilities ?? { levels: FALLBACK_LEVELS, offMode: 'unknown' as const }

  useEffect(() => {
    if (!enabled) return
    if (cacheable && currentModel && resolvedCapabilities.has(capabilityKey)) return
    let alive = true
    void (async () => {
      if (!currentModel) {
        const fallback: ThinkingCapabilities = { levels: FALLBACK_LEVELS, offMode: 'unknown' }
        setSnapshot({ key: capabilityKey, capabilities: fallback })
        return
      }
      try {
        const capabilities = await readCapabilities(capabilityKey, currentModel, currentProviderId, cacheable)
        if (alive && session === environmentReadScope()) {
          setSnapshot({ key: capabilityKey, capabilities })
        }
      } catch {
        // Failed/stale capability lookups must never rewrite the saved choice.
      }
    })()
    return () => { alive = false }
  }, [enabled, cacheable, capabilityKey, currentProviderId, currentModel, session])

  // null（未显式设置）按默认档处理；存的档若不在当前模型的支持列表里（换模型最常见：
  // 在 gpt-5.6 选了 xhigh 再切回 gpt-5）就地收敛，UI 永远高亮一个真实存在的等级。
  const effective = useMemo<ThinkingLevel>(() => {
    const current = value ?? DEFAULT_LEVEL
    const keepOff = current === 'off' && (!coerceUnavailable || offMode !== 'unsupported')
    if (keepOff || levels.includes(current) || (!coerceUnavailable && levels.length === 0)) return current
    const fixed = levels.includes(DEFAULT_LEVEL) ? DEFAULT_LEVEL : levels.at(-1) ?? DEFAULT_LEVEL
    return fixed as ThinkingLevel
  }, [value, levels, coerceUnavailable, offMode])

  // 收敛结果要落盘，否则按钮显示 High、请求却仍按存着的 xhigh 发出去，直接吃 provider 的 400。
  useEffect(() => {
    if (!enabled || !currentModel || !loaded || session !== environmentReadScope() || version !== hostVersion()) return
    if (levels.length > 0 && effective !== (value ?? DEFAULT_LEVEL)) onChange?.(effective)
  }, [enabled, effective, loaded, value, levels, onChange, session, currentModel, version])

  const options = useMemo<ThinkingLevelOption[]>(
    () => [
      ...(offMode !== 'unsupported' || value === 'off'
        ? [{ value: 'off' as const, label: offMode === 'upfront_only' ? 'Off (up-front)' : LABELS.off, disabled: offMode === 'unsupported' }]
        : []),
      ...(levels.length === 0 && (offMode === 'supported' || value === 'off')
        ? [{ value: 'high' as const, label: 'On', disabled: false }]
        : []),
      ...levels.map((level) => ({ value: level as ThinkingLevel, label: LABELS[level] ?? level, disabled: false })),
    ],
    [levels, offMode, value],
  )

  // Toggle-only models remain editable; stale Off choices must remain visible.
  const hidden = !enabled
    || offMode === 'not_applicable'
    || (levels.length === 0 && offMode !== 'supported' && value !== 'off')

  const notice = offMode === 'upfront_only'
    ? (lang === 'zh' ? 'Off 仅关闭回答前的思考，工具调用之间仍可能思考。' : 'Off disables up-front thinking; thinking between tool calls may continue.')
    : offMode === 'unknown'
      ? (lang === 'zh' ? '尚未确认此模型是否支持关闭思考。' : 'Thinking-off support has not been verified for this model.')
      : null
  const effectiveLabel = effective === 'off' && offMode === 'unsupported'
    ? (lang === 'zh' ? 'Off 不可用' : 'Off unavailable')
    : options.find(option => option.value === effective)?.label ?? LABELS[effective] ?? effective

  return { hidden, loaded, effective, effectiveLabel, options, notice }
}
