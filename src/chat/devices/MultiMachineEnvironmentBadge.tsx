import { environmentView } from '../../api/environmentView'
import { DeviceColorDot, DeviceEmblem } from '../../components/DeviceGlyph'
import { deviceLabels } from '../../components/deviceLabels'
import { useLang } from '../../components/i18n'
import { useEnvironmentRuntimeSnapshot } from '../../environment-runtime/public/index'
import type { ChatProject } from '../types'

export function ProjectEnvironmentBadge({
  project,
  variant = 'dot',
}: {
  project: Pick<ChatProject, 'id' | 'environment_id' | 'environmentId'>
  variant?: 'dot' | 'emblem'
}) {
  const snapshot = useEnvironmentRuntimeSnapshot()
  const zh = useLang() === 'zh'
  const enabledEntries = snapshot.entries.filter(entry => entry.enabled)
  if (enabledEntries.length <= 1) return null

  // Projects without an explicit owner come from the currently displayed host.
  const ownerId = project.environment_id || project.environmentId
  const environmentId = ownerId || environmentView().environmentId || snapshot.defaultEnvironmentId || snapshot.primaryLocalEnvironmentId || 'local'
  const entry = snapshot.entries.find(item => item.target.environmentId === environmentId)
  const label = entry ? deviceLabels(snapshot.entries)(entry)
    : ownerId || (zh ? '当前设备' : 'Current device')
  const allIds = enabledEntries.map(item => item.target.environmentId)
  const isLocal = environmentId === snapshot.primaryLocalEnvironmentId || entry?.target.kind === 'PrimaryLocal'
  const state = snapshot.states[environmentId]
  const online = isLocal || !state || state.phase === 'connected' || state.phase === 'connecting'

  if (variant === 'emblem') {
    return (
      <DeviceEmblem
        environmentId={environmentId}
        allIds={allIds}
        label={label}
        online={online}
        size={16}
        testId={`project-env-badge-${project.id}`}
      />
    )
  }

  return (
    <DeviceColorDot
      environmentId={environmentId}
      allIds={allIds}
      label={label}
      online={online}
      testId={`project-env-badge-${project.id}`}
    />
  )
}
