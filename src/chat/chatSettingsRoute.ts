import { parseSettingsTab, type SettingsTab } from '../settings/public/tabs'
import { pluginCenterHash } from './chatRoutes'
import { chatRouteKind, decodeChatRouteId, pathFromHash } from './routeCodec'

export type ChatSettingsRoute = { tab: SettingsTab }

export function chatSettingsHash(route: ChatSettingsRoute): string {
  if (route.tab === 'chat') return '#chat/settings'
  const query = new URLSearchParams({ tab: route.tab })
  return `#chat/settings?${query}`
}

export type LegacyPluginCenterRedirect =
  | { view: 'plugins'; hash: string }
  | { view: 'skill'; hash: '#chat/skill' }
  | { view: 'mcp'; hash: '#chat/mcp' }

/** 旧 `#chat/settings?tab=plugins...` 链接回退到独立的插件 / Skill / MCP 中心页。 */
export function getLegacyPluginCenterRedirect(hash: string): LegacyPluginCenterRedirect | null {
  const path = pathFromHash(hash)
  if (chatRouteKind(path) !== 'settings') return null
  const query = new URLSearchParams(hash.split('?')[1])
  const tab = query.get('tab') ?? decodeChatRouteId('chat/settings/', path)
  if (tab !== 'plugins') return null
  const section = query.get('section')
  if (section === 'skill') return { view: 'skill', hash: '#chat/skill' }
  if (section === 'mcp') return { view: 'mcp', hash: '#chat/mcp' }
  const pluginId = query.get('pluginId')
  return {
    view: 'plugins',
    hash: pluginCenterHash(pluginId),
  }
}

export function getChatSettingsRoute(hash: string): ChatSettingsRoute | null {
  const path = pathFromHash(hash)
  switch (chatRouteKind(path)) {
    case 'sessions': return { tab: 'sessions' }
    case 'assistants': return { tab: 'assistants' }
    case 'settings': {
      if (getLegacyPluginCenterRedirect(hash)) return null
      const query = new URLSearchParams(hash.split('?')[1])
      const tab = parseSettingsTab(query.get('tab') ?? decodeChatRouteId('chat/settings/', path)) ?? 'chat'
      return { tab }
    }
    default: return null
  }
}
