import { useCallback, useMemo, useRef } from 'react'
import type { ModelProvider } from '../api/tauri'
import type { I18n, Lang } from '../components/i18n'
import { isProviderEnabled, type SelectOption } from '../settings/public/providers'
import { useThinkingLevel, type ThinkingLevelOption, type ThinkingLevelState } from './composer/useThinkingLevel'
import { externalAgentLabel } from './externalAgentLabels'
import { useExternalAgents } from './externalRuntimeCatalog'
import type { DetectedExternalAgent, ThinkingLevel } from './types'

export interface RuntimeExternalAgentEntry {
  id: string
  name: string
  version?: string | null
  available: boolean
}

export function formatUnavailableAgentLabel(name: string, lang: Lang): string {
  return lang === 'zh' ? `${name} · 当前不可用` : `${name} · Unavailable`
}

/**
 * Builds the selectable external CLI list from detected available agents while
 * preserving any currently bound CLI that is offline, uninstalled, or disabled.
 */
export function buildRuntimeExternalAgents(
  availableAgents: readonly DetectedExternalAgent[],
  allAgents: readonly DetectedExternalAgent[],
  selectedExternalId?: string | null,
): RuntimeExternalAgentEntry[] {
  const entries: RuntimeExternalAgentEntry[] = availableAgents.map((agent) => ({
    id: agent.id,
    name: agent.name,
    version: agent.version,
    available: agent.available && !agent.disabled,
  }))
  const boundId = selectedExternalId?.trim()
  if (boundId && !entries.some((entry) => entry.id === boundId)) {
    const known = allAgents.find((agent) => agent.id === boundId)
    entries.push({
      id: boundId,
      name: known?.name ?? externalAgentLabel(boundId),
      version: known?.version,
      available: false,
    })
  }
  return entries
}

export function useRuntimeAgentCatalog({
  conversationId,
  enabled = true,
  selectedExternalId,
}: {
  conversationId?: string | null
  enabled?: boolean
  selectedExternalId?: string | null
} = {}) {
  const expected = selectedExternalId?.trim() || null
  const { agents, availableAgents, status, retry } = useExternalAgents(conversationId, enabled, expected)
  const entries = useMemo(
    () => buildRuntimeExternalAgents(availableAgents, agents, expected),
    [availableAgents, agents, expected],
  )
  const isSelectedUnavailable = Boolean(
    expected && !availableAgents.some((agent) => agent.id === expected),
  )
  return {
    agents,
    availableAgents,
    entries,
    status,
    retry,
    isSelectedUnavailable,
  }
}

export function isThinkingLevel(value: string): value is ThinkingLevel {
  return value === 'off'
    || value === 'low'
    || value === 'medium'
    || value === 'high'
    || value === 'xhigh'
    || value === 'max'
}

/**
 * Wraps `useThinkingLevel` for configuration forms where `null` means
 * "follow global / chat default" and must never be overwritten by convergence.
 */
export function useBuiltinThinkingField({
  enabled,
  value,
  providerId,
  model,
  onChange,
  lang,
}: {
  enabled: boolean
  value: ThinkingLevel | null
  providerId: string
  model: string
  onChange: (level: ThinkingLevel) => void
  lang: Lang
}): ThinkingLevelState {
  const onChangeRef = useRef(onChange)
  onChangeRef.current = onChange
  const handleConverge = useCallback(
    (level: ThinkingLevel) => {
      if (!enabled || !value) return
      onChangeRef.current(level)
    },
    [enabled, value],
  )

  return useThinkingLevel({
    enabled,
    value,
    currentProviderId: enabled ? providerId : '',
    currentModel: enabled ? model : '',
    onChange: handleConverge,
    lang,
  })
}

function localizedThinkingLabel(option: ThinkingLevelOption, t: I18n): string {
  if (option.value === 'off') {
    return option.label === 'Off' ? t.chatSchedulesThinkingOff : option.label
  }
  if (option.value === 'low') return t.chatSchedulesThinkingLow
  if (option.value === 'medium') return t.chatSchedulesThinkingMedium
  if (option.value === 'high') {
    return option.label === 'High' ? t.chatSchedulesThinkingHigh : option.label
  }
  return option.label
}

export function buildBuiltinThinkingSelectOptions(
  thinking: ThinkingLevelState,
  value: ThinkingLevel | null,
  t: I18n,
  defaultLabel?: string,
): SelectOption[] {
  const options: SelectOption[] = []
  if (defaultLabel !== undefined) {
    options.push({ value: '', label: defaultLabel })
  }
  for (const option of thinking.options) {
    if (option.disabled && option.value !== value) continue
    options.push({
      value: option.value,
      label: localizedThinkingLabel(option, t),
    })
  }
  if (value && !options.some((option) => option.value === value)) {
    options.push({
      value,
      label: localizedThinkingLabel({ value, label: value, disabled: false }, t),
    })
  }
  return options
}

export function withOrphanSelectOption(
  options: SelectOption[],
  value: string,
  orphanLabel?: string,
): SelectOption[] {
  if (!value || options.some((option) => option.value === value)) return options
  const orphan: SelectOption = { value, label: orphanLabel ?? value }
  if (options[0]?.value === '') return [options[0], orphan, ...options.slice(1)]
  return [orphan, ...options]
}

export function providerModelIds(provider?: ModelProvider): string[] {
  if (!provider) return []
  const enabled = provider.enabledModels ?? []
  return enabled.length > 0 ? enabled : (provider.availableModels ?? [])
}

export function buildBuiltinCombinedModelOptions(
  providers: readonly ModelProvider[],
  currentValue: string,
  defaultLabel: string,
): SelectOption[] {
  const options: SelectOption[] = [{ value: '', label: defaultLabel }]
  for (const provider of providers.filter(isProviderEnabled)) {
    for (const model of providerModelIds(provider)) {
      options.push({
        value: `${provider.id}:${model}`,
        label: model,
        title: `${provider.name} / ${model}`,
      })
    }
  }
  return withOrphanSelectOption(options, currentValue)
}

export function buildBuiltinProviderOptions(
  providers: readonly ModelProvider[],
  selectedProviderId: string,
  defaultLabel: string,
  lang: Lang,
): SelectOption[] {
  const enabled = providers.filter(isProviderEnabled)
  const options: SelectOption[] = [
    { value: '', label: defaultLabel },
    ...enabled.map((provider) => ({ value: provider.id, label: provider.name })),
  ]
  if (!selectedProviderId || options.some((option) => option.value === selectedProviderId)) {
    return options
  }
  const known = providers.find((provider) => provider.id === selectedProviderId)
  const label = known
    ? formatUnavailableAgentLabel(known.name || known.id, lang)
    : formatUnavailableAgentLabel(selectedProviderId, lang)
  return withOrphanSelectOption(options, selectedProviderId, label)
}

export function buildBuiltinProviderModelOptions(
  providers: readonly ModelProvider[],
  selectedProviderId: string,
  selectedModel: string,
  defaultLabel: string,
): SelectOption[] {
  if (!selectedProviderId) {
    return [{ value: '', label: defaultLabel }]
  }
  const provider = providers.find((item) => item.id === selectedProviderId)
  const options = providerModelIds(provider).map((model) => ({ value: model, label: model }))
  return withOrphanSelectOption(options, selectedModel)
}
