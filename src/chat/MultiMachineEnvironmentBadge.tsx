import { environmentView } from '../api/environmentView'
import { MachineGlyph } from '../components/DeviceGlyph'
import { deviceLabels } from '../components/deviceLabels'
import { useLang } from '../components/i18n'
import { useEnvironmentRuntimeSnapshot } from '../environment-runtime/public/index'
import type { ChatProject } from './types'

export function ProjectEnvironmentBadge({ project }: { project: Pick<ChatProject, 'id' | 'environment_id' | 'environmentId'> }) {
  const snapshot = useEnvironmentRuntimeSnapshot()
  const zh = useLang() === 'zh'
  if (snapshot.entries.filter(entry => entry.enabled).length <= 1) return null

  // Projects without an explicit owner come from the currently displayed host.
  const ownerId = project.environment_id || project.environmentId
  const environmentId = ownerId || environmentView().environmentId || snapshot.defaultEnvironmentId || snapshot.primaryLocalEnvironmentId
  const entry = snapshot.entries.find(item => item.target.environmentId === environmentId)
  const label = entry ? deviceLabels(snapshot.entries)(entry)
    : ownerId || (zh ? '当前设备' : 'Current device')

  return (
    <span
      data-testid={`project-env-badge-${project.id}`}
      role="img"
      aria-label={label}
      title={label}
      className="project-device ml-auto inline-flex size-5 shrink-0 items-center justify-center text-[var(--text-muted)] hover:text-[var(--text)]"
    >
      <MachineGlyph machine={entry?.machine} />
    </span>
  )
}
