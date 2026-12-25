import type { ReactNode } from 'react'
import { useLang, useT } from '../../components/i18n'
import { Select } from '../../settings/public/controls'
import type { ScheduledTaskTarget } from '../../api/scheduledTaskContracts'
import {
  BuiltinModelSelectField,
  BuiltinThinkingSelectField,
  ExternalAgentDiscoveryStatus,
  ExternalCliRuntimeFields,
} from '../RuntimeConfigFields'
import { formatUnavailableAgentLabel, useRuntimeAgentCatalog } from '../runtimeConfig'
import type { ThinkingLevel } from '../types'

type NewTarget = Extract<ScheduledTaskTarget, { kind: 'newConversation' }>

export function ScheduledRuntimeFields({ target, onChange, projectField }: {
  target: NewTarget
  onChange: (target: NewTarget) => void
  projectField?: ReactNode
}) {
  const t = useT()
  const lang = useLang()
  const runtime = target.agentRuntime
  const selectedExternalId = runtime?.kind === 'external' ? (runtime.externalAgentId ?? '') : ''
  const { agents, availableAgents, entries, status, retry } = useRuntimeAgentCatalog({
    selectedExternalId: selectedExternalId || null,
  })
  const selectedAgent = runtime?.kind === 'external' ? selectedExternalId : runtime?.kind ?? ''

  const agentField = (
    <div className="kv-task-field">
      <span className="kv-task-field-label">{t.chatRuntimeAgent}</span>
      <Select
        value={selectedAgent}
        ariaLabel={t.chatRuntimeAgent}
        options={[
          { value: '', label: t.chatSchedulesDefaultModel },
          { value: 'builtin', label: t.chatAutomationKivioAgent },
          { value: 'chat', label: t.chatAutomationKivioChat },
          ...entries.map((agent) => ({
            value: agent.id,
            label: agent.available ? agent.name : formatUnavailableAgentLabel(agent.name, lang),
          })),
        ]}
        onChange={value => {
          if (value === selectedAgent) return
          const next: NewTarget = { kind: 'newConversation', projectId: target.projectId }
          if (value === 'builtin' || value === 'chat') next.agentRuntime = { kind: value }
          else if (value) next.agentRuntime = { kind: 'external', externalAgentId: value }
          onChange(next)
        }}
      />
      <ExternalAgentDiscoveryStatus
        status={status}
        availableCount={availableAgents.length}
        retry={retry}
        showEmptyHint
        hintClassName="kv-task-field-hint"
      />
    </div>
  )

  return <>
    {projectField ? (
      <div className="kv-task-grid-2">
        {projectField}
        {agentField}
      </div>
    ) : agentField}
    {runtime?.kind === 'external' && (
      <ExternalCliRuntimeFields
        key={runtime.externalAgentId}
        runtime={runtime}
        agents={agents}
        projectId={target.projectId}
        onChange={agentRuntime => onChange({ ...target, agentRuntime })}
      />
    )}
    {(runtime?.kind === 'builtin' || runtime?.kind === 'chat') && (
      <div className="kv-task-grid-2">
        <div className="kv-task-field">
          <span className="kv-task-field-label">{t.chatSchedulesModel}</span>
          <BuiltinModelSelectField
            providerId={target.providerId}
            model={target.model}
            defaultLabel={t.chatSchedulesDefaultModel}
            onChange={(providerId, model) => onChange({ ...target, providerId, model })}
          />
        </div>
        <BuiltinThinkingSelectField
          label={t.chatSchedulesThinkingLevel}
          defaultLabel={t.chatSchedulesFollowGlobal}
          providerId={target.providerId ?? ''}
          model={target.model ?? ''}
          value={(target.thinkingLevel as ThinkingLevel | null) ?? null}
          onChange={(thinkingLevel) => onChange({
            ...target,
            thinkingLevel: thinkingLevel as NewTarget['thinkingLevel'],
          })}
        />
      </div>
    )}
  </>
}
