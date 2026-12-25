import { createContext, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { isBotGroupSeatConversationId } from '../../api/botContracts'
import { getSharedEnvironmentRegistry, scopedEntityKey, useEditorOwner, type ShellThreadRow } from '../../environment-runtime/public/index'
import { observeDeviceWorkbench, type DeviceDirectory } from './DeviceWorkbenchData'

const noSubscription = () => () => {}

export function useSidebarCatalog(enabled: boolean, shared = false) {
  const registry = getSharedEnvironmentRegistry()
  const runtime = useSyncExternalStore(shared ? noSubscription : registry.subscribe, registry.getSnapshot)
  const owner = useEditorOwner(registry)
  const observerRef = useRef<ReturnType<typeof observeDeviceWorkbench> | null>(null)
  const [summaries, setSummaries] = useState<DeviceDirectory[]>([])
  const hosts = runtime.entries.filter(entry => entry.enabled)
  const combined = enabled && hosts.length > 1
  useEffect(() => {
    if (!combined) return
    const observer = observeDeviceWorkbench(registry, setSummaries, 'sidebar')
    observerRef.current = observer
    return () => {
      observerRef.current = null
      observer.dispose()
    }
  }, [registry, combined])
  const catalog = useMemo(() => combined ? summaries.filter(host =>
    runtime.states[host.environmentId]?.phase !== 'blocked' && runtime.entries.some(entry =>
      entry.enabled && entry.target.environmentId === host.environmentId)) : [], [combined, summaries, runtime])
  const devices = useMemo(() => catalog.filter(host => host.environmentId !== owner),
    [catalog, owner])
  return { runtime, owner, hosts, devices, catalog, refresh: () => observerRef.current?.refresh() }
}

export type SidebarDirectory = ReturnType<typeof useSidebarCatalog>
export const SidebarCatalogContext = createContext<SidebarDirectory | null>(null)

export function useSidebarDevices(enabled: boolean) {
  const shared = useContext(SidebarCatalogContext)
  const fallback = useSidebarCatalog(!shared && enabled, !!shared)
  return shared ?? fallback
}

// Only disclosure state crosses the keyed chat boundary. All identifiers
// stored here include the owning environment and (for groups) the group kind.
function useIdSet() {
  return useState(() => new Set<string>())
}

export function useSidebarDisclosures() {
  return {
    collapsed: useIdSet(),
    expandedLists: useIdSet(),
    botTopics: useIdSet(),
    allBotTopics: useIdSet(),
    forkParents: useIdSet(),
    allForkParents: useIdSet(),
  }
}

type SidebarDisclosures = ReturnType<typeof useSidebarDisclosures>
export const SidebarDisclosureContext = createContext<SidebarDisclosures | null>(null)

export function useSidebarDisclosure(group: keyof SidebarDisclosures) {
  const shared = useContext(SidebarDisclosureContext)
  const standalone = useIdSet()
  return shared?.[group] ?? standalone
}

// Background summaries are navigation links. Never pass an unscoped foreign ID
// to the current host's edit, reorder, delete or conversation actions.
export interface DeviceThread {
  id: string
  host: DeviceDirectory
  thread: ShellThreadRow
  key: string
  pinned: boolean
  updated_at: number
}

export function otherDeviceThreads(devices: DeviceDirectory[], kind: 'chat' | 'bot' = 'chat') {
  return devices.flatMap(host => {
    const homes = new Set(host.snapshot?.bots.map(bot => bot.homeConversationId))
    return (host.snapshot?.threads ?? []).flatMap(thread => {
      if (thread.archived || thread.archivedAt != null || thread.lineage?.relationshipToParent === 'subagent'
        || isBotGroupSeatConversationId(thread.id)
        || (kind === 'bot') !== !!thread.botId || homes.has(thread.id)) return []
      const time = typeof thread.updatedAt === 'string' ? Date.parse(thread.updatedAt) / 1000 : thread.updatedAt
      return [{
        key: scopedEntityKey(host.environmentId, thread.id), id: thread.id, host, thread,
        pinned: !!thread.pinned || thread.pinnedAt != null,
        updated_at: Number.isFinite(time) ? (time > 1e12 ? time / 1000 : time) : 0,
      }]
    })
  })
}
