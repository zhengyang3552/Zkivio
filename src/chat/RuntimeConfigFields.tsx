import { useMemo } from 'react'
import { Check } from 'lucide-react'
import { concreteCliModelId } from '../api/cliModelId'
import type { ModelProvider } from '../api/tauri'
import { Button } from '../components/Button'
import { useLang, useT } from '../components/i18n'
import { Select, Toggle } from '../settings/public/controls'
import { deriveDshPresetModes, derivePermissionModes, useDshCustomPresets } from './composer/permissionModes'
import { withExternalModel } from './externalModelEffort'
import { formatEffortLabel, formatServiceTierLabel, useExternalModelCatalog } from './externalRuntimeCatalog'
import { ModelSelector } from './ModelSelector'
import {
  buildBuiltinProviderModelOptions,
  buildBuiltinProviderOptions,
  buildBuiltinThinkingSelectOptions,
  isThinkingLevel,
  providerModelIds,
  useBuiltinThinkingField,
  withOrphanSelectOption,
} from './runtimeConfig'
import type { AgentRuntimeConfig, DetectedExternalAgent, ThinkingLevel } from './types'

export function ExternalAgentDiscoveryStatus({
  status,
  availableCount,
  retry,
  showEmptyHint = false,
  hintClassName = 'text-xs text-[var(--text-muted)]',
}: {
  status: 'loading' | 'ready' | 'failed'
  availableCount: number
  retry: () => void
  showEmptyHint?: boolean
  hintClassName?: string
}) {
  const t = useT()
  if (status === 'loading') {
    return <span role="status" className={hintClassName}>{t.chatSchedulesFindingCli}</span>
  }
  if (status === 'failed') {
    return (
      <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
        <span role="status">{t.externalAgentsDetectFailed}</span>
        <Button size="sm" variant="ghost" onClick={retry}>{t.chatRetry}</Button>
      </div>
    )
  }
  if (showEmptyHint && status === 'ready' && availableCount === 0) {
    return <span className={hintClassName}>{t.chatSchedulesNoCli}</span>
  }
  return null
}

export function BuiltinModelSelectField({
  providerId,
  model,
  defaultLabel,
  onChange,
}: {
  providerId: string | null | undefined
  model: string | null | undefined
  defaultLabel: string
  onChange: (providerId: string | null, model: string | null) => void
}) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <Button
        size="sm"
        variant={model ? 'ghost' : 'default'}
        aria-pressed={!model}
        onClick={() => onChange(null, null)}
      >
        {!model && <Check size={12} strokeWidth={2.2} className="text-[var(--accent)]" aria-hidden="true" />}
        {defaultLabel}
      </Button>
      <ModelSelector
        portal
        currentProviderId={providerId ?? ''}
        currentModel={model ?? ''}
        onModelChange={(nextProviderId, nextModel) => onChange(nextProviderId, nextModel)}
      />
    </div>
  )
}

export function BuiltinThinkingSelectField({
  enabled = true,
  label,
  defaultLabel,
  providerId,
  model,
  value,
  onChange,
  fieldClassName = 'kv-task-field',
  labelClassName = 'kv-task-field-label',
  hintClassName = 'kv-task-field-hint',
}: {
  enabled?: boolean
  label: string
  defaultLabel: string
  providerId: string
  model: string
  value: ThinkingLevel | null
  onChange: (level: ThinkingLevel | null) => void
  fieldClassName?: string
  labelClassName?: string
  hintClassName?: string
}) {
  const t = useT()
  const lang = useLang()
  const thinking = useBuiltinThinkingField({
    enabled,
    value,
    providerId,
    model,
    onChange: (converged) => onChange(converged),
    lang,
  })
  const options = useMemo(
    () => buildBuiltinThinkingSelectOptions(thinking, value, t, defaultLabel),
    [defaultLabel, t, thinking, value],
  )

  if (thinking.hidden && !value) return null

  return (
    <div className={fieldClassName}>
      <span className={labelClassName}>{label}</span>
      <Select
        value={value ?? ''}
        ariaLabel={label}
        onChange={(next) => {
          onChange(isThinkingLevel(next) ? next : null)
        }}
        options={options}
      />
      {value === 'off' && thinking.notice && (
        <span className={hintClassName}>{thinking.notice}</span>
      )}
    </div>
  )
}

export function ExternalCliRuntimeFields({
  runtime,
  agents,
  projectId,
  readOnly = false,
  modelOnly = false,
  modelLabel,
  defaultModelLabel,
  onChange,
}: {
  runtime: AgentRuntimeConfig
  agents: DetectedExternalAgent[]
  projectId?: string | null
  readOnly?: boolean
  modelOnly?: boolean
  modelLabel?: string
  defaultModelLabel?: string
  onChange: (runtime: AgentRuntimeConfig) => void
}) {
  const t = useT()
  const catalog = useExternalModelCatalog({
    agentRuntime: runtime,
    projectId,
    readOnly,
    onModelChange: (model, effort, tier, source) => {
      // Keep CLI defaults unresolved until the user picks a concrete model/effort.
      if (source !== 'catalog') onChange(withExternalModel(runtime, model, effort, tier))
    },
  })
  const permissions = derivePermissionModes({ target: 'titlebar', agentRuntime: runtime, agents })
  const presets = deriveDshPresetModes(runtime, useDshCustomPresets(runtime))
  const cliDefault = { value: '', label: defaultModelLabel ?? t.externalAgentsNativeProviderDefault }
  const hasReasoning = !modelOnly && catalog.reasoningOptions.some((option) => option.id !== 'default')
  const hasPermissions = !modelOnly && permissions.options.length > 0
  const hasPresets = !modelOnly && presets.options.length > 0

  const explicitModel = concreteCliModelId(runtime.externalModel)
  const selectedModelValue = explicitModel ? (catalog.activeModelId ?? explicitModel) : ''
  const selectedReasoningValue = runtime.externalReasoning
    ?? (explicitModel && catalog.activeModelId !== explicitModel ? (catalog.reasoningDisplayId ?? '') : '')

  const modelOptions = useMemo(
    () => withOrphanSelectOption(
      [cliDefault, ...catalog.models.map((model) => ({ value: model.id, label: model.label || model.id }))],
      selectedModelValue,
    ),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [catalog.models, cliDefault.label, selectedModelValue],
  )
  const reasoningOptions = useMemo(
    () => withOrphanSelectOption(
      [
        cliDefault,
        ...catalog.reasoningOptions
          .filter((option) => option.id !== 'default')
          .map((option) => ({ value: option.id, label: formatEffortLabel(option.id, option.label) })),
      ],
      selectedReasoningValue,
    ),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [catalog.reasoningOptions, cliDefault.label, selectedReasoningValue],
  )

  const resolvedModelLabel = modelLabel ?? t.chatSchedulesModel

  if (modelOnly) {
    return (
      <div className="space-y-1.5">
        <Select
          value={selectedModelValue}
          ariaLabel={resolvedModelLabel}
          placeholder={t.chatSelectModel}
          onChange={(id) => {
            const model = catalog.models.find((item) => item.id === id)
            if (model) catalog.selectModel(model)
            else if (!id) onChange(withExternalModel(runtime, 'default', null, null))
            else onChange(withExternalModel(runtime, id, null, null))
          }}
          options={modelOptions}
        />
        {catalog.initialLoading && (
          <span role="status" className="block text-xs text-[var(--text-muted)]">{t.chatRuntimeProbingModels}</span>
        )}
        {catalog.source === 'fallback' && !catalog.loading && (
          <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
            <span role="status" title={catalog.probeError ?? undefined}>{t.chatRuntimeProbeFailed}</span>
            <Button size="sm" variant="ghost" onClick={() => catalog.reload(true)}>{t.chatRetry}</Button>
          </div>
        )}
      </div>
    )
  }

  return (
    <>
      <div className={hasReasoning ? 'kv-task-grid-2' : 'kv-task-field'}>
        <div className="kv-task-field">
          <span className="kv-task-field-label">{resolvedModelLabel}</span>
          <Select
            value={selectedModelValue}
            ariaLabel={resolvedModelLabel}
            onChange={(id) => {
              const model = catalog.models.find((item) => item.id === id)
              if (model) catalog.selectModel(model)
              else if (!id) onChange(withExternalModel(runtime, 'default', null, null))
            }}
            options={modelOptions}
          />
          {catalog.initialLoading && <span role="status" className="kv-task-field-hint">{t.chatRuntimeProbingModels}</span>}
          {catalog.source === 'fallback' && !catalog.loading && (
            <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
              <span role="status" title={catalog.probeError ?? undefined}>{t.chatRuntimeProbeFailed}</span>
              <Button size="sm" variant="ghost" onClick={() => catalog.reload(true)}>{t.chatRetry}</Button>
            </div>
          )}
        </div>
        {hasReasoning && (
          <div className="kv-task-field">
            <span className="kv-task-field-label">{t.chatSchedulesThinkingLevel}</span>
            <Select
              value={selectedReasoningValue}
              ariaLabel={t.chatSchedulesThinkingLevel}
              onChange={(value) => catalog.selectReasoning(value || null)}
              options={reasoningOptions}
            />
          </div>
        )}
      </div>
      {(hasPermissions || hasPresets) && (
        <div className={hasPermissions && hasPresets ? 'kv-task-grid-2' : 'kv-task-field'}>
          {hasPermissions && (
            <div className="kv-task-field">
              <span className="kv-task-field-label">{t.chatPermission}</span>
              <Select
                value={permissions.current}
                ariaLabel={t.chatPermission}
                onChange={(value) => onChange({ ...runtime, externalSandbox: value || null })}
                options={permissions.options}
              />
            </div>
          )}
          {hasPresets && (
            <div className="kv-task-field">
              <span className="kv-task-field-label">{t.chatSwitchAgentPreset}</span>
              <Select
                value={presets.current}
                ariaLabel={t.chatSwitchAgentPreset}
                onChange={(value) => onChange({ ...runtime, externalAgentPreset: value })}
                options={presets.options}
              />
            </div>
          )}
        </div>
      )}
      {catalog.serviceTiers.length === 1 && (
        <div className="kv-task-toggle-row">
          <span>{t.chatFastMode}</span>
          <Toggle checked={catalog.fastOn} ariaLabel={t.chatFastMode} onChange={catalog.toggleFast} />
        </div>
      )}
      {catalog.serviceTiers.length > 1 && (
        <div className="kv-task-field">
          <span className="kv-task-field-label">{t.chatSpeedMode}</span>
          <Select
            value={catalog.activeServiceTier?.id ?? ''}
            ariaLabel={t.chatSpeedMode}
            onChange={(value) => catalog.selectServiceTier(value || null)}
            options={[
              { value: '', label: t.chatSpeedStandard },
              ...catalog.serviceTiers.map((tier) => ({
                value: tier.id,
                label: formatServiceTierLabel(tier.id, tier.label),
              })),
            ]}
          />
        </div>
      )}
    </>
  )
}

export function BuiltinProviderModelFields({
  providers,
  providerId,
  model,
  providerLabel,
  modelLabel,
  defaultLabel,
  onChange,
}: {
  providers: readonly ModelProvider[]
  providerId: string
  model: string
  providerLabel: string
  modelLabel: string
  defaultLabel: string
  onChange: (providerId: string, model: string) => void
}) {
  const lang = useLang()
  const providerOptions = useMemo(
    () => buildBuiltinProviderOptions(providers, providerId, defaultLabel, lang),
    [defaultLabel, lang, providerId, providers],
  )
  const modelOptions = useMemo(
    () => buildBuiltinProviderModelOptions(providers, providerId, model, defaultLabel),
    [defaultLabel, model, providerId, providers],
  )

  return (
    <>
      <label className="block">
        <span className="mb-1 block text-[11.5px] text-[var(--text-muted)]">{providerLabel}</span>
        <Select
          value={providerId}
          ariaLabel={providerLabel}
          onChange={(nextProviderId) => {
            const provider = providers.find((item) => item.id === nextProviderId)
            onChange(nextProviderId, providerModelIds(provider)[0] ?? '')
          }}
          options={providerOptions}
        />
      </label>
      <label className="block">
        <span className="mb-1 block text-[11.5px] text-[var(--text-muted)]">{modelLabel}</span>
        <Select
          value={model}
          ariaLabel={modelLabel}
          onChange={(nextModel) => onChange(providerId, nextModel)}
          options={modelOptions}
        />
      </label>
    </>
  )
}
