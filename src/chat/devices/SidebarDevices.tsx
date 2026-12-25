import { orderGroupConversations } from '../conversationPins'
import { editorIntent } from '../composer/editorIntent'
import { useMemo, type ReactNode } from 'react'
import { useBotReturns } from '../bots/useBotReturns'
import { ChevronRight, Layers } from 'lucide-react'
import { FolderIcon as Folder } from '../../components/FileIcon'
import { ProjectIcon } from '../ProjectIcon'
import { AgentIcon } from '../../components/AgentIcon'
import { DeviceColorDot, DeviceEmblem } from '../../components/DeviceGlyph'
import { i18n, type Lang } from '../../components/i18n'
import { scopedEntityKey, useEnvironmentRuntimeSnapshot } from '../../environment-runtime/public/index'
import { SidebarCatalogContext, SidebarDisclosureContext, useSidebarCatalog, useSidebarDisclosures } from './useSidebarDevices'
import type { DeviceThread } from './useSidebarDevices'
import type { DeviceDirectory } from './DeviceWorkbenchData'
import type { DeviceWorkbenchTarget } from './DeviceWorkbench'

export type NavigateDevice = (target: DeviceWorkbenchTarget) => void

export function SidebarDeviceProvider({ enabled, children }: { enabled: boolean; children: ReactNode }) {
  const directory = useSidebarCatalog(enabled)
  useBotReturns(enabled && directory.hosts.length > 1, directory.catalog)
  const disclosures = useSidebarDisclosures()
  return <SidebarCatalogContext.Provider value={directory}>
    <SidebarDisclosureContext.Provider value={disclosures}>{children}</SidebarDisclosureContext.Provider>
  </SidebarCatalogContext.Provider>
}

export function SidebarDeviceGlyph({ host, className = 'ml-auto' }: {
  host: { environmentId?: string; label: string; online?: boolean }
  className?: string
}) {
  const snapshot = useEnvironmentRuntimeSnapshot()
  const allIds = snapshot.entries.filter(e => e.enabled).map(e => e.target.environmentId)
  return (
    <DeviceEmblem
      environmentId={host.environmentId || host.label}
      allIds={allIds}
      label={host.label}
      online={host.online ?? true}
      size={18}
      showTooltip
      tooltipSide="right"
      focusable={false}
      className={className}
    />
  )
}

export function DeviceThreadLink({ row, navigate, lang, nested, cardLayout, active = false }: {
  cardLayout?: boolean
  row: DeviceThread; navigate: NavigateDevice; lang: Lang; nested?: boolean; active?: boolean
}) {
  const { host, thread } = row
  const isRunning = thread.status === 'running'
  const layout = cardLayout
    ? 'kv-conv-row gap-1.5 py-2 pl-[26px] pr-2 leading-5'
    : 'kv-conv-row h-8 gap-1 pl-[26px] pr-1.5 leading-5'
  const project = cardLayout && thread.projectId ? host.snapshot?.projects.find(item => item.id === thread.projectId) : null
  const set = cardLayout && thread.setId ? host.snapshot?.sets.find(item => item.id === thread.setId) : null
  return (
    <button type="button" disabled={!host.ready} {...editorIntent(host.environmentId)}
      title={cardLayout ? undefined : host.label} aria-description={cardLayout ? undefined : host.label}
      aria-current={active ? 'page' : undefined}
      className={`relative flex w-full min-w-0 items-center rounded-lg text-left text-[13px] disabled:opacity-50 ${layout}${active ? ' is-active' : ' hover:bg-[var(--theme-surface-hover)]'}`}
      onClick={() => navigate({ kind: 'conversation', environmentId: host.environmentId, id: thread.id })}>
      <span aria-hidden="true" className={`pointer-events-none absolute left-1.5 flex h-5 w-[18px] items-center justify-center ${cardLayout ? 'top-2' : 'top-1/2 -translate-y-1/2'}`}>
        <span
          className="kv-run-mark"
          data-running={isRunning ? '' : undefined}
          data-mark={!isRunning && !active && thread.unread ? 'unread' : undefined}
        >
          {isRunning && (
            <span className="kv-run-mark-ring" aria-hidden="true">
              <i /><i /><i /><i /><i /><i /><i /><i /><i />
            </span>
          )}
        </span>
      </span>
      <span className="min-w-0 flex-1">
        <span className={nested ? 'block truncate' : 'kv-conv-title-window block overflow-hidden whitespace-nowrap'}>
          {thread.title || i18n[lang].chatLibUntitled}
        </span>
        {cardLayout && <span className="mt-0.5 flex h-5 items-center gap-1.5 text-[11px] text-neutral-500">
          {set ? <Layers size={14} className="shrink-0" style={{ color: set.color ?? undefined }} />
            : project && <ProjectIcon name={project.name} color={project.color} />}
          <span className="min-w-0 flex-1 truncate">{set ? i18n[lang].chatSetPrefix + ' · ' + set.name : project?.name}</span>
          {thread.externalAgentId && <AgentIcon id={thread.externalAgentId} size={14} />}
        </span>}
      </span>
      {!cardLayout && thread.externalAgentId && <AgentIcon id={thread.externalAgentId} size={14} />}
      {!nested && cardLayout && <SidebarDeviceGlyph host={host} className="self-start" />}
    </button>
  )
}

export function DeviceGroups({
  host, kind, threads, previewLimit, navigate, lang, collapsed, onToggle, showAll, onToggleAll,
  activeConversationId, activeEnvironmentId,
}: {
  host: DeviceDirectory
  kind: 'project' | 'set'
  threads: DeviceThread[]
  previewLimit: number
  navigate: NavigateDevice
  lang: Lang
  collapsed: ReadonlySet<string>
  onToggle: (key: string) => void
  showAll: ReadonlySet<string>
  onToggleAll: (key: string) => void
  activeConversationId?: string
  activeEnvironmentId?: string
}) {
  const { snapshot, environmentId } = host
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()
  const enabledIds = useMemo(
    () => runtimeSnapshot.entries.filter(e => e.enabled).map(e => e.target.environmentId),
    [runtimeSnapshot.entries],
  )
  const grouped = useMemo(() => {
    const groups = new Map<string, DeviceThread[]>()
    for (const row of threads) {
      if (row.host !== host) continue
      const id = kind === 'project' ? row.thread.projectId : row.thread.setId
      if (!id) continue
      const entries = groups.get(id)
      if (entries) entries.push(row)
      else groups.set(id, [row])
    }
    for (const [id, entries] of groups) {
      const pins = host.conversationPins?.[id]
      groups.set(id, orderGroupConversations(entries, Array.isArray(pins) ? pins : []))
    }
    return groups
  }, [host, kind, threads])
  if (!snapshot) return null
  const rows = kind === 'project' ? snapshot.projects.filter(p => p.archivedAt == null)
    : snapshot.sets
  return rows.map(item => {
    const key = scopedEntityKey(environmentId, kind + ':' + item.id)
    const children = grouped.get(item.id) ?? []
    const visible = showAll.has(key) ? children : children.slice(0, previewLimit)
    const expanded = !collapsed.has(key)
    const target = { environmentId, kind, id: item.id }
    const itemColor = 'color' in item ? item.color : undefined
    const folderGlyph = (
      <span className="relative inline-flex shrink-0 items-center justify-center">
        {kind === 'project'
          ? <Folder open={expanded} size={15} className="shrink-0 text-neutral-500" />
          : (
            <Layers
              size={15}
              strokeWidth={1.75}
              className={`shrink-0 ${itemColor ? '' : 'text-neutral-500'}`}
              style={itemColor ? { color: itemColor } : undefined}
            />
          )}
        <DeviceColorDot
          environmentId={environmentId}
          allIds={enabledIds}
          label={host.label}
          online={host.online}
        />
      </span>
    )
    const setChevron = kind === 'set' ? (
      <ChevronRight
        size={13}
        strokeWidth={2}
        className={`shrink-0 text-neutral-400 transition-transform dark:text-neutral-500 ${expanded ? 'rotate-90' : ''}`}
      />
    ) : null
    return (
      <div key={key} className="min-w-0">
        <div className="kv-sidebar-group-row flex min-w-0 items-center rounded-lg hover:bg-[var(--theme-surface-hover)]">
          {children.length > 0 && (
            <button
              type="button"
              className={`inline-flex shrink-0 items-center justify-end gap-1.5 py-1 text-[var(--text-muted)] ${kind === 'set' ? 'pl-2' : 'w-[23px]'} ${!host.ready ? 'opacity-50' : ''}`}
              aria-expanded={expanded}
              aria-label={(expanded ? i18n[lang].chatCollapseNamed : i18n[lang].chatExpandNamed).replace('{name}', item.name)}
              onClick={() => onToggle(key)}
            >
              {setChevron}
              {folderGlyph}
            </button>
          )}
          <button type="button" disabled={!host.ready} {...editorIntent(environmentId)}
            className={`flex min-w-0 flex-1 items-center gap-1.5 py-1 pr-2 text-left text-[13px] font-medium text-neutral-600 disabled:opacity-50 ${children.length ? 'pl-1.5' : 'pl-2'}`}
            title={host.label} aria-label={`${item.name} · ${host.label}`}
            onClick={() => navigate(target)}>
            {!children.length && (
              <>
                {setChevron}
                {folderGlyph}
              </>
            )}
            <span className="min-w-0 truncate">{item.name}</span>
          </button>
        </div>
        {expanded && visible.length > 0 && (
          <div className="py-0.5">
            {visible.map(row => (
              <DeviceThreadLink
                key={row.key}
                row={row}
                nested
                lang={lang}
                navigate={navigate}
                active={Boolean(activeConversationId && host.environmentId === activeEnvironmentId && row.id === activeConversationId)}
              />
            ))}
          </div>
        )}
        {expanded && children.length > previewLimit && (
          <button type="button" className="ml-5 rounded-md px-1.5 py-0.5 text-left text-[13px] font-medium text-neutral-400 hover:bg-[var(--theme-surface-hover)]"
            onClick={() => onToggleAll(key)}>
            {showAll.has(key) ? i18n[lang].chatShowLess : i18n[lang].chatShowMore}
          </button>
        )}
      </div>
    )
  })
}
