import { portableBotAvatar, type BotSummary } from '../../api/botContracts'
import { deviceLabels } from '../../components/deviceLabels'
import { scopedEntityKey } from '../../environment-runtime/public/index'
import { otherDeviceThreads, type DeviceThread, type SidebarDirectory } from '../devices/useSidebarDevices'

type SidebarBot = Pick<BotSummary, 'id' | 'name' | 'avatar' | 'paused' | 'homeConversationId'
  | 'needsYouCount' | 'workingCount' | 'unseenItemActivity' | 'soulSummary'> & { color?: string }

export interface SidebarBotRow {
  key: string
  environmentId: string
  owner?: { label: string; machine?: string }
  bot: SidebarBot
  editable?: BotSummary
  ready: boolean
  running?: boolean
  homeUnread?: boolean
  linkedTopics: DeviceThread[]
}

// One ordered list feeds the full rows, collapsed previews and counters. Only
// an authoritative snapshot of the open host carries editing capabilities.
export function sidebarBotRows(
  bots: BotSummary[], directory: SidebarDirectory | undefined, ready: boolean,
): SidebarBotRow[] {
  const activeId = directory?.owner ?? ''
  const current = (owner?: SidebarBotRow['owner']): SidebarBotRow[] => bots.map(bot => ({
    key: scopedEntityKey(activeId, bot.id), environmentId: activeId, owner,
    bot, editable: bot, ready: true, linkedTopics: [],
  }))
  if (!directory || directory.hosts.length < 2) return current()
  const label = deviceLabels(directory.hosts)
  return directory.hosts.flatMap(entry => {
    const environmentId = entry.target.environmentId
    const owner = { label: label(entry), machine: entry.machine }
    if (environmentId === activeId && ready) return current(owner)
    const host = directory.catalog.find(item => item.environmentId === environmentId)
    if (!host?.snapshot) return []
    const threads = new Map(host.snapshot.threads.map(thread => [thread.id, thread]))
    const topics = new Map<string, DeviceThread[]>()
    for (const topic of otherDeviceThreads([host], 'bot')) {
      const id = topic.thread.botId
      if (!id) continue
      const group = topics.get(id)
      if (group) group.push(topic)
      else topics.set(id, [topic])
    }
    return host.snapshot.bots.map(item => {
      const linkedTopics = topics.get(item.id) ?? []
      linkedTopics.sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updated_at - a.updated_at)
      const home = item.homeConversationId ? threads.get(item.homeConversationId) : undefined
      return {
        key: scopedEntityKey(environmentId, item.id), environmentId, owner,
        bot: {
          id: item.id, name: item.name, homeConversationId: item.homeConversationId,
          avatar: portableBotAvatar(item.avatar), color: item.color ?? undefined,
          paused: !!item.paused, soulSummary: item.soulSummary,
          needsYouCount: item.needsYouCount ?? 0, workingCount: item.workingCount ?? 0,
          unseenItemActivity: !!item.unseenItemActivity,
        },
        ready: host.ready && environmentId !== activeId,
        running: !!item.runningCount || home?.status === 'running' || linkedTopics.some(t => t.thread.status === 'running'),
        homeUnread: home?.unread, linkedTopics,
      }
    })
  })
}
