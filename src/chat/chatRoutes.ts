import { hashPath } from './browserRoute'
import {
  chatRouteKind,
  decodeChatRouteId,
  decodeConversationRouteId,
  encodeChatRouteId,
} from './routeCodec'

export { hashPath } from './browserRoute'
export { isChatSettingsPath } from './routeCodec'

/**
 * 聊天窗口的 hash 路由判定与解析。
 *
 * 纯函数，单列一个 .ts 模块：既便于直接单测，也避免从组件文件导出非组件符号
 * （会破坏 React Fast Refresh，见 settings/memoryLayers.ts 的同类处理）。
 */

/** @deprecated 助手页已迁入设置 → 助手；保留判定用于旧 `#chat/assistants` 重定向。 */
export function isChatAssistantCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'assistants'
}

export function isChatOnboardingRoute(path: string): boolean {
  return chatRouteKind(path) === 'onboarding'
}

export function isChatSkillCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'skill'
}

export function isChatPluginCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'plugins'
}

/** @deprecated 对话库已迁入设置；保留判定用于把旧 `#chat/sessions` 重定向到设置 → 对话库。 */
export function isChatSessionCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'sessions'
}

export function isChatAutomationsPath(path: string): boolean {
  return chatRouteKind(path) === 'automations'
}

export function isChatSchedulesPath(path: string): boolean {
  return chatRouteKind(path) === 'schedules'
}

/** `#chat/automations/{id}` 的 id；列表页返回 null。 */
export function getRouteAutomationId(): string | null {
  const path = hashPath()
  return decodeChatRouteId('chat/automations/', path)
}

/** `#chat/schedules` 下的任务列表、运行看板、工作区板和任务详情。 */
export type ScheduleRoute =
  | { view: 'list' }
  | { view: 'runs' }
  | { view: 'workspaces' }
  | { view: 'detail'; taskId: string }

export function getScheduleRoute(path = hashPath()): ScheduleRoute {
  if (path === 'chat/schedules/runs') return { view: 'runs' }
  if (path === 'chat/schedules/workspaces') return { view: 'workspaces' }
  const id = decodeChatRouteId('chat/schedules/', path)
  if (id) return { view: 'detail', taskId: id }
  return { view: 'list' }
}

export function isChatMcpCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'mcp'
}

export function isChatKnowledgeCenterPath(path: string): boolean {
  return chatRouteKind(path) === 'knowledge'
}

/** 已移除的阅读/扩展页：仅保留旧链接识别，回退到聊天。 */
export function isChatReadingPath(path: string): boolean {
  return chatRouteKind(path) === 'reading'
}

export function isChatExtensionsPath(path: string): boolean {
  return chatRouteKind(path) === 'extensions'
}

export function isChatNotesPath(path: string): boolean {
  return chatRouteKind(path) === 'notes'
}

export function isChatBotGroupsPath(path: string): boolean {
  return chatRouteKind(path) === 'groups'
}

export function getRouteBotGroup(path = hashPath()): { groupId: string; threadId: string | null } | null {
  if (!path.startsWith('chat/groups/')) return null
  const rest = path.slice('chat/groups/'.length)
  if (!rest) return null
  const parts = rest.split('/').filter(Boolean)
  if (parts.length === 0 || parts.length > 2) return null
  try {
    const groupId = decodeURIComponent(parts[0])
    const threadId = parts[1] ? decodeURIComponent(parts[1]) : null
    return groupId ? { groupId, threadId } : null
  } catch {
    return null
  }
}

export function botGroupHash(groupId: string, threadId?: string | null): string {
  const base = `#${encodeChatRouteId('chat/groups/', groupId)}`
  return threadId ? `${base}/${encodeURIComponent(threadId)}` : base
}

export function isChatMediaPath(path: string): boolean {
  return chatRouteKind(path) === 'media'
}

/** 已移除的作品页：仅保留旧链接识别，回退到聊天。 */
export function isChatArtifactsPath(path: string): boolean {
  return chatRouteKind(path) === 'artifacts'
}

export function getRouteGroup() {
  const hash = window.location.hash
  if (!hash.startsWith('#chat?')) return null
  const params = new URLSearchParams(hash.slice(6))
  const projectId = params.get('project')
  const setId = params.get('set')
  return projectId || setId ? { projectId, setId } : null
}

/**
 * 从当前 hash 解析会话 id；非会话路由返回 null。
 * 中心页（settings / assistants / skill / mcp / notes / sessions / plugins / automations / schedules / …）一律排除。
 */
export function getRouteConversationId(): string | null {
  return decodeConversationRouteId(hashPath())
}

export function isChatPopoutRoute(path: string): boolean {
  return chatRouteKind(path) === 'popout'
}

/** 把 hash 换成目标值；已是目标值则不写（避免多余的 hashchange）。 */
export function setHash(next: string): void {
  if (window.location.hash !== next) {
    window.location.hash = next
  }
}

/** 扩展中心页导航高亮：只跟当前 view 走，设置页不算。 */
export type ChatExtensionsNavItem = 'assistants' | 'skill' | 'mcp' | 'knowledge' | 'notes' | 'tasks' | 'plugins' | 'media'

export function extensionsNavItemForView(chatView: string): ChatExtensionsNavItem | null {
  if (chatView === 'plugins') return 'plugins'
  if (chatView === 'skill') return 'skill'
  if (chatView === 'mcp') return 'mcp'
  if (chatView === 'media') return 'media'
  if (chatView === 'knowledge') return 'knowledge'
  if (chatView === 'notes') return 'notes'
  if (chatView === 'automations' || chatView === 'schedules') return 'tasks'
  return null
}

export function conversationHash(conversationId: string | null): string {
  return conversationId ? `#${encodeChatRouteId('chat/', conversationId)}` : '#chat'
}

export function automationHash(automationId: string): string {
  return `#${encodeChatRouteId('chat/automations/', automationId)}`
}

export function scheduleHash(taskId: string): string {
  return `#${encodeChatRouteId('chat/schedules/', taskId)}`
}

export function scheduleRunsHash(): string {
  return '#chat/schedules/runs'
}

export function workspaceBoardHash(): string {
  return '#chat/schedules/workspaces'
}

export function pluginCenterHash(pluginId?: string | null): string {
  return pluginId ? `#${encodeChatRouteId('chat/plugins/', pluginId)}` : '#chat/plugins'
}
