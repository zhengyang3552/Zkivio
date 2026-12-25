import type { JSX } from 'react'
import type { SidebarExtensionShortcutId } from '../../api/tauri'
import type { I18n, Lang } from '../../components/i18n'
import {
  AgentIcon,
  KnowledgeIcon,
  McpIcon,
  MediaIcon,
  NotesIcon,
  PluginIcon,
  SkillIcon,
} from '../NavIcons'

export type { SidebarExtensionShortcutId }

export interface SidebarExtensionShortcutMeta {
  id: SidebarExtensionShortcutId
  label: (t: I18n) => string
  description: (lang: Lang) => string
  icon: (props: { size?: number; strokeWidth?: number; className?: string }) => JSX.Element
}

export const DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS: readonly SidebarExtensionShortcutId[] = [
  'plugins',
  'knowledge',
  'media',
  'notes',
]

export const SIDEBAR_EXTENSION_SHORTCUT_CATALOG: readonly SidebarExtensionShortcutMeta[] = [
  {
    id: 'plugins',
    label: (t) => t.chatNavPlugins,
    description: (lang) =>
      lang === 'zh'
        ? '插件市场，内含插件、Skill 与 MCP 切换'
        : 'Plugin marketplace with Plugins, Skill, and MCP tabs',
    icon: PluginIcon,
  },
  {
    id: 'skill',
    label: () => 'Skill',
    description: (lang) =>
      lang === 'zh'
        ? '直达技能（Skill）管理页'
        : 'Jump directly to Skill management',
    icon: SkillIcon,
  },
  {
    id: 'mcp',
    label: () => 'MCP',
    description: (lang) =>
      lang === 'zh'
        ? '直达 MCP 服务管理页'
        : 'Jump directly to MCP server management',
    icon: McpIcon,
  },
  {
    id: 'knowledge',
    label: (t) => t.chatNavKnowledge,
    description: (lang) =>
      lang === 'zh'
        ? '本地知识库与检索索引'
        : 'Local knowledge bases and retrieval indexes',
    icon: KnowledgeIcon,
  },
  {
    id: 'media',
    label: (t) => t.chatNavMedia,
    description: (lang) =>
      lang === 'zh'
        ? '生图与多媒体作品管理'
        : 'Image generation and media gallery',
    icon: MediaIcon,
  },
  {
    id: 'notes',
    label: (t) => t.chatNavNotes,
    description: (lang) =>
      lang === 'zh'
        ? '本地笔记与文件夹'
        : 'Local notes and folders',
    icon: NotesIcon,
  },
  {
    id: 'assistants',
    label: (t) => t.chatNavAssistants,
    description: (lang) =>
      lang === 'zh'
        ? '已移至「设置 → Agent → 助手」，可按需固定回侧边栏'
        : 'Moved to Settings → Agent → Assistants; pin back if needed',
    icon: AgentIcon,
  },
]

const CATALOG_BY_ID = new Map<SidebarExtensionShortcutId, SidebarExtensionShortcutMeta>(
  SIDEBAR_EXTENSION_SHORTCUT_CATALOG.map((item) => [item.id, item]),
)

export function getSidebarExtensionShortcutMeta(
  id: SidebarExtensionShortcutId,
): SidebarExtensionShortcutMeta | undefined {
  return CATALOG_BY_ID.get(id)
}

export function resolveSidebarExtensionShortcuts(
  raw?: readonly string[] | null,
): SidebarExtensionShortcutId[] {
  if (raw === undefined || raw === null) {
    return [...DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS]
  }
  const seen = new Set<SidebarExtensionShortcutId>()
  const out: SidebarExtensionShortcutId[] = []
  for (const item of raw) {
    const trimmed = item.trim() as SidebarExtensionShortcutId
    if (!CATALOG_BY_ID.has(trimmed) || seen.has(trimmed)) continue
    seen.add(trimmed)
    out.push(trimmed)
  }
  return out
}

export function areSidebarExtensionShortcutsDefault(
  ids: readonly SidebarExtensionShortcutId[],
): boolean {
  if (ids.length !== DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS.length) return false
  return ids.every((id, index) => id === DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS[index])
}
