import { FolderIcon as FolderOpen } from '../../components/FileIcon'
import { ErrorNotice } from '../../components/AppNotice'
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { ArrowLeft, ChevronRight, ExternalLink, GitBranch, Loader2, MoreHorizontal, Plus, RefreshCw, Settings2 } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import { isRemoteWebSession } from '../../api/remoteBridge'
import { environmentView } from '../../api/environmentView'
import { useEnvironmentRuntimeSnapshot } from '../../environment-runtime/public/index'
import { MachineGlyph } from '../../components/DeviceGlyph'
import { deviceLabels } from '../../components/deviceLabels'
import type { Marketplace, MarketplacePlugin, MarketPlugin } from '../../api/market'
import type { PluginPackage } from '../../api/pluginPackages'
import { Button, IconButton } from '../../components/Button'
import { confirmDialog } from '../../components/dialogQueue'
import { useLang } from '../../components/i18n'
import { SearchInput, Select, Toggle } from '../../settings/public/controls'
import { DefaultPluginIcon } from '../../settings/public/icons'
import { useWindowStore } from '../../utils/windowStore'
import { AddMenuButton, CenterHeader } from '../public/pluginCenter'
import { PluginImportDialog } from './PluginImportDialog'
import { MarketplaceDialog } from './MarketplaceDialog'
import { claudeMarketplaceIcon, marketDetailHash, marketHash, marketPluginIdFromHash, pluginAction } from './marketModel'
import { PluginContents } from './PluginContents'
import {
  checkMarketUpdates,
  ensureMarketInventory,
  entryKey,
  legacyMarketHost,
  marketDeviceBusy,
  marketWindow,
  packageKey,
  refreshMarketInventory,
  runCatalogPlugin,
  runInstallEntry,
  runRemovePackage,
  runSetEnabled,
  runTogglePackage,
  runUninstall,
  selectMarketDevice,
  subscribeMarketWindow,
  type ImportKind,
  type MarketIntent,
} from './marketOperations'
import './market.css'

/** 离开再回来时保留搜索词与滚动位置。 */
const viewState = { query: '', scroll: 0 }
/** 分组折叠时露出的条目数（两列各三行）。 */
const SECTION_PREVIEW = 6
const CONTRIBUTION_GUIDE = 'https://github.com/kivio-app/kivio-plugins'
type Scope = 'public' | 'official' | 'community' | 'personal'

export type MarketPageProps = {
  heading?: ReactNode
  /** 嵌入设置页时由宿主管理详情选中态（不改写 window.location.hash）。 */
  selectedId?: string | null
  onSelectId?: (id: string | null) => void
  /** 用插件的主 Skill 开一个新对话。 */
  onUse: (plugin: MarketPlugin) => Promise<void>
  /** 安装、卸载、加载切换后刷新对话里的 Skill 列表。 */
  onSkillsChanged: () => void
}

function PluginIcon({ plugin, src, size = 'md' }: { plugin?: MarketPlugin; src?: string; size?: 'md' | 'lg' }) {
  const [failedSrc, setFailedSrc] = useState<string | null>(null)
  const logo = src ?? plugin?.manifest.icon
  return (
    <span className={`kv-market-icon is-${size}`} aria-hidden="true">
      {logo && logo !== failedSrc ? <img className="kv-market-logo" src={logo} alt="" draggable={false} loading="lazy" referrerPolicy="no-referrer" onError={() => setFailedSrc(logo)} />
        : <DefaultPluginIcon size={size === 'lg' ? 30 : 18} strokeWidth={1.75} />}
    </span>
  )
}

export function MarketPage({ onUse, onSkillsChanged, heading, selectedId, onSelectId }: MarketPageProps) {
  const zh = useLang() === 'zh'
  const text = (cn: string, en: string) => (zh ? cn : en)
  const [state] = useWindowStore(marketWindow)
  const { snapshot, packages, packageError, markets, marketError, loading, loadError, busyIds, actionError, remoteId, checking, checkError } = state
  const [marketDialog, setMarketDialog] = useState<'add' | 'manage' | null>(null)
  const [scope, setScope] = useState<Scope>('public')
  const readOnly = legacyMarketHost(state)
  const runtime = useEnvironmentRuntimeSnapshot()
  const devices = runtime.entries.filter(entry => entry.enabled)
  const deviceName = deviceLabels(devices)
  const primaryId = runtime.primaryLocalEnvironmentId
  const targetId = remoteId ?? primaryId
  const target = devices.find(entry => entry.target.environmentId === targetId)
  const targetLabel = target ? deviceName(target) : remoteId ?? text('本机', 'This device')
  const showDevice = devices.length > 1 || !!remoteId
  const targetMatchesChat = () => targetId ? targetId === environmentView().environmentId : !isRemoteWebSession()
  const scopes: Scope[] = ['public', 'official', 'community']
  if (!remoteId) scopes.push('personal')
  const scopeLabels = { public: text('公开', 'Public'), official: text('官方', 'Official'), community: text('社区', 'Community'), personal: text('个人', 'Personal') }
  const contribute = () => void api.openExternal(CONTRIBUTION_GUIDE)
  const refreshLocal = scope === 'personal' || readOnly
  const registryStatus = () => {
    if (readOnly) return text('旧版设备 · 只读', 'Older host · Read only')
    if (checking) return text('正在检查更新…', 'Checking for updates…')
    if (checkError) return snapshot.plugins.length
      ? text('检查失败 · 使用本地目录', 'Check failed · Local catalog')
      : text('检查失败', 'Check failed')
    if (!snapshot.registry) return text('内置目录', 'Bundled catalog')
    return text(`市场版本 #${snapshot.registry.sequence}`, `Catalog #${snapshot.registry.sequence}`)
  }
  const [importKind, setImportKind] = useState<ImportKind | null>(null)
  const [query, setQuery] = useState(viewState.query)
  const [hashSelected, setHashSelected] = useState(marketPluginIdFromHash)
  const controlledSelection = onSelectId !== undefined
  const selected = controlledSelection ? (selectedId ?? null) : hashSelected
  const [expanded, setExpanded] = useState<Record<string, boolean>>({})
  const scroller = useRef<HTMLDivElement>(null)
  const selectPlugin = (id: string | null) => {
    if (onSelectId) {
      onSelectId(id)
      return
    }
    window.location.hash = id ? marketDetailHash(id) : marketHash()
  }
  const surface = useRef({ marketDialog, importKind, onUse, onSkillsChanged, controlledSelection, selected, onSelectId, targetMatchesChat })
  surface.current = { marketDialog, importKind, onUse, onSkillsChanged, controlledSelection, selected, onSelectId, targetMatchesChat }

  useEffect(() => {
    const onSkills = () => { if (surface.current.targetMatchesChat()) surface.current.onSkillsChanged() }
    const onIntent = (intent: MarketIntent): void | Promise<void> => {
      const current = surface.current
      const activeId = () => (current.controlledSelection ? current.selected : marketPluginIdFromHash())
      const navigateTo = (id: string | null) => {
        if (current.onSelectId) {
          current.onSelectId(id)
          return
        }
        window.location.hash = id ? marketDetailHash(id) : marketHash()
      }
      if (intent.type === 'market-added') {
        if (current.marketDialog !== 'add') return
        setScope('personal')
        setQuery('')
        setMarketDialog(null)
        return
      }
      if (intent.type === 'imported') {
        if (current.importKind !== intent.kind) return
        setImportKind(null)
        setScope('personal')
        setQuery('')
        navigateTo(packageKey(intent.plugin))
        return
      }
      if (intent.type === 'open-package') {
        const currentId = activeId()
        const onList = current.controlledSelection ? currentId === null : window.location.hash === marketHash()
        if (currentId === intent.entryKey || onList) {
          navigateTo(packageKey({ id: intent.packageId }))
        }
        return
      }
      if (intent.type === 'leave-package') {
        if (activeId() !== intent.packageKey) return
        setScope('personal')
        navigateTo(null)
        return
      }
      if (intent.type === 'use-plugin' && current.targetMatchesChat() && activeId() === intent.plugin.manifest.id) {
        return current.onUse(intent.plugin)
      }
    }
    return subscribeMarketWindow({ onSkills, onIntent })
  }, [remoteId])

  useEffect(() => {
    // A web view has no embedded host. Bind its initial target once, never follow editor navigation.
    if (isRemoteWebSession() && !remoteId) {
      selectMarketDevice(environmentView().environmentId || runtime.defaultEnvironmentId)
      return
    }
    ensureMarketInventory()
    if (!isTauriRuntime()) return
    window.addEventListener('focus', ensureMarketInventory)
    return () => window.removeEventListener('focus', ensureMarketInventory)
  }, [remoteId, runtime.defaultEnvironmentId])

  useEffect(() => {
    if (controlledSelection) return
    const onHash = () => { setHashSelected(marketPluginIdFromHash()) }
    onHash()
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  }, [controlledSelection])
  useEffect(() => { viewState.query = query }, [query])
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = selected ? 0 : viewState.scroll
  }, [selected])

  const matches = (plugin: MarketPlugin) => {
    if (scope === 'community' || scope === 'official') {
      if ((plugin.manifest.channel ?? 'official') !== scope) return false
    }
    const q = query.trim().toLowerCase()
    return !q || `${plugin.manifest.name} ${plugin.manifest.summary}`.toLowerCase().includes(q)
  }
  // 「已安装」是固定的快捷入口：公开与个人插件放在一起，不受搜索和范围切换影响。
  const installed = snapshot.plugins.filter((p) => p.local?.status === 'ready')
  const sections = useMemo(() => {
    const listed = snapshot.plugins.filter(matches)
    const buckets = new Map<string, MarketPlugin[]>()
    for (const plugin of listed) {
      const id = plugin.manifest.categoryIds[0] || 'other'
      buckets.set(id, [...(buckets.get(id) ?? []), plugin])
    }
    const ordered = snapshot.categories.flatMap((category) => {
      const group = buckets.get(category.id)
      if (!group?.length) return []
      buckets.delete(category.id)
      return [{ id: category.id, name: category.name, items: group }]
    })
    for (const [id, items] of buckets) ordered.push({ id, name: id === 'other' ? text('其他', 'Other') : id, items })
    return ordered
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [snapshot, query, zh, scope])

  const chosen = snapshot.plugins.find((p) => p.manifest.id === selected)
  // Web links can reference a newer release than the device's cached catalog.
  // Personal imports and third-party entries use namespaced keys.
  const canRetryCatalog = selected && !selected.includes(':') && !readOnly && isTauriRuntime()
  const chosenPackage = packages.find(p => packageKey(p) === selected)
  const bundledPackageIds = new Set(snapshot.plugins.flatMap(p => p.local?.packageId ? [p.local.packageId] : []))
  const ownPackages = packages.filter(p => !bundledPackageIds.has(p.id))
  const personal = ownPackages.filter(p => `${p.name} ${p.description}`.toLowerCase().includes(query.trim().toLowerCase()))
  const entryPackage = (market: Marketplace, entry: MarketplacePlugin) => packages.find(p => p.marketplace?.source === market.source && p.marketplace?.plugin === entry.name)
  const packageIcon = (plugin: PluginPackage) => claudeMarketplaceIcon(plugin.marketplace?.source, plugin.marketplace?.plugin ?? plugin.name)
  const chosenEntry = markets.flatMap(market => market.plugins.map(entry => ({ market, entry }))).find(({ market, entry }) => entryKey(market, entry) === selected)
  const catalogSections = markets.map(market => ({ market, entries: market.plugins.filter(entry => `${entry.name} ${entry.displayName} ${entry.description} ${entry.category}`.toLowerCase().includes(query.trim().toLowerCase())) })).filter(section => section.entries.length > 0)
  const standalone = personal.filter(p => !markets.some(market => market.source === p.marketplace?.source && market.plugins.some(entry => entry.name === p.marketplace?.plugin)))
  const openPackage = (plugin: PluginPackage) => { selectPlugin(packageKey(plugin)) }
  const removePackage = async (plugin: PluginPackage) => {
    const ok = await confirmDialog({ title: text('移除插件', 'Remove plugin'),
      message: text(`移除「${plugin.name}」？导入的插件及其能力将被移除。`, `Remove "${plugin.name}" and its imported capabilities?`),
      confirmLabel: text('移除', 'Remove'), danger: true })
    if (ok) void runRemovePackage(plugin)
  }

  const actionLabel = (action: ReturnType<typeof pluginAction>) => ({
    install: text('安装', 'Install'),
    repair: text('重新配置', 'Repair'),
    use: text('使用', 'Use'),
    'enable-use': text('加载并使用', 'Load and use'),
  })[action]

  const primaryButton = (plugin: MarketPlugin, variant: 'default' | 'primary' = 'default') => {
    const busy = busyIds.has(plugin.manifest.id)
    if (plugin.local?.status === 'ready' && !targetMatchesChat()) return null
    if (plugin.local?.status !== 'ready' && plugin.manifest.compatible === false) return null
    return (
      <Button variant={variant} size="sm" disabled={busy} onClick={() => void runCatalogPlugin(plugin)}>
        {busy && <Loader2 size={14} className="animate-spin" />}
        {actionLabel(pluginAction(plugin))}
      </Button>
    )
  }

  const updateButton = (plugin: MarketPlugin) => {
    const busy = busyIds.has(plugin.manifest.id)
    if (!plugin.local?.updateAvailable || plugin.local.status !== 'ready' || plugin.manifest.compatible === false) return null
    return <Button size="sm" disabled={busy} title={plugin.manifest.version} onClick={() => void runCatalogPlugin(plugin, 'update')}>
      {busy && <Loader2 size={14} className="animate-spin" />}
      {text('更新', 'Update')}
    </Button>
  }

  const statusText = (plugin: MarketPlugin) => {
    if (!plugin.local) return ''
    if (plugin.local.status === 'failed') return text('需修复', 'Needs repair')
    return plugin.local.enabled ? '' : text('未加载', 'Not loaded')
  }

  /** 列表行：左侧图标与名称打开详情，右侧放一个动作。三类来源共用同一行结构。 */
  const marketRow = (key: string, icon: ReactNode, name: string, description: string | null | undefined, onOpen: () => void, action: ReactNode) => (
    <article className="kv-market-row" key={key}>
      <button type="button" className="kv-market-row-info" onClick={onOpen}>
        {icon}
        <span className="min-w-0"><strong>{name}</strong><span title={description || undefined}>{description}</span></span>
      </button>
      <span className="kv-market-row-actions">{action}</span>
    </article>
  )
  const installButton = (busy: boolean, onClick: () => void) => (
    <IconButton variant="ghost" size="md" label={text('安装', 'Install')} disabled={busy} onClick={onClick}>
      {busy ? <Loader2 size={16} className="animate-spin" /> : <Plus size={18} />}
    </IconButton>
  )
  const moreButton = (name: string, onClick: () => void) => (
    <IconButton variant="ghost" size="md" label={text(`${name} 更多操作`, `More options for ${name}`)} onClick={onClick}><MoreHorizontal size={18} /></IconButton>
  )
  /** 分组默认只露前几行，点标题展开全部；搜索时直接给出全部匹配项。 */
  const renderSection = (key: string, title: string, rows: ReactNode[]) => {
    const expandable = !query.trim() && rows.length > SECTION_PREVIEW
    const open = !!expanded[key]
    return (
      <section className="kv-market-section" key={key}>
        <h2>{expandable ? (
          <button type="button" className="kv-market-section-toggle" aria-expanded={open}
            title={open ? text('收起', 'Show less') : text(`查看全部 ${rows.length} 个`, `Show all ${rows.length}`)}
            onClick={() => setExpanded(current => ({ ...current, [key]: !current[key] }))}>
            <span>{title}</span><ChevronRight size={16} className={open ? 'is-open' : undefined} aria-hidden="true" />
          </button>
        ) : <span>{title}</span>}<span className="kv-market-section-count">{rows.length}</span></h2>
        <div className="kv-market-rows">{expandable && !open ? rows.slice(0, SECTION_PREVIEW) : rows}</div>
      </section>
    )
  }

  const uninstall = async (plugin: MarketPlugin) => {
    const ok = await confirmDialog({
      title: text('卸载插件', 'Uninstall plugin'),
      message: text(
        `从「${targetLabel}」卸载「${plugin.manifest.name}」？市场安装的 Skill 会被移除，你自己的文件和外部 CLI 不受影响。`,
        `Uninstall "${plugin.manifest.name}" from "${targetLabel}"? Market-installed skills are removed; your own files and external CLIs are kept.`,
      ),
      confirmLabel: text('卸载', 'Uninstall'),
      danger: true,
    })
    if (ok && marketWindow.getSnapshot().remoteId === remoteId) void runUninstall(plugin.manifest.id)
  }

  const sourceUrl = snapshot.registry && chosen
    ? `${CONTRIBUTION_GUIDE}/tree/${snapshot.registry.commit}/plugins/${chosen.manifest.details ? 'bundled/' : ''}${chosen.manifest.id}`
    : null
  const sourceInfo = chosen && <>
    <dt>{text('来源', 'Source')}</dt><dd>{scopeLabels[chosen.manifest.channel ?? 'official']}</dd>
    {sourceUrl && <>
      <dt>{text('源码', 'Source code')}</dt>
      <dd><Button variant="ghost" size="sm" onClick={() => void api.openExternal(sourceUrl)}>GitHub <ExternalLink size={13} /></Button></dd>
    </>}
    {chosen.local?.installedVersion && chosen.local.installedVersion !== chosen.manifest.version && <><dt>{text('已安装版本', 'Installed version')}</dt><dd>{chosen.local.installedVersion}</dd></>}
    {chosen.manifest.minHostVersion && <><dt>{text('最低要求', 'Requires')}</dt><dd>Kivio {chosen.manifest.minHostVersion}</dd></>}
  </>

  const detail = chosen && (
    <div className="kv-market-detail">
      <nav className="kv-market-crumbs" aria-label={text('位置', 'Breadcrumb')}>
        <button type="button" onClick={() => { selectPlugin(null) }}>
          <ArrowLeft size={14} />{text('插件', 'Plugins')}
        </button>
        <span>/</span>
        <span>{chosen.manifest.name}</span>
        {showDevice && <span className="kv-market-device-label"><MachineGlyph machine={target?.machine} />{targetLabel}</span>}
      </nav>
      <div className="kv-market-detail-hero">
        <PluginIcon plugin={chosen} size="lg" />
        <header className="kv-market-detail-head">
          <h1>{chosen.manifest.name}</h1>
          {!readOnly && <div className="kv-market-detail-actions">
            {chosen.local?.status === 'ready' && (
              <label className="kv-market-load">
                <span>{chosen.local.enabled ? text('已加载', 'Loaded') : text('未加载', 'Not loaded')}</span>
                <Toggle
                  checked={chosen.local.enabled}
                  disabled={busyIds.has(chosen.manifest.id)}
                  ariaLabel={text(`加载 ${chosen.manifest.name}`, `Load ${chosen.manifest.name}`)}
                  onChange={(enabled) => void runSetEnabled(chosen.manifest.id, enabled)}
                />
              </label>
            )}
            {chosen.local && <Button size="sm" disabled={busyIds.has(chosen.manifest.id)} onClick={() => void uninstall(chosen)}>{text('卸载', 'Uninstall')}</Button>}
            {updateButton(chosen)}
            {primaryButton(chosen, 'primary')}
          </div>}
        </header>
        <p className="kv-market-summary">{chosen.manifest.summary}</p>
      </div>
      {readOnly && <p className="kv-market-warning">{text(`请更新「${targetLabel}」上的 Kivio 以管理插件。`, `Update Kivio on ${targetLabel} to manage plugins.`)}</p>}
      {chosen.manifest.compatible === false && <p className="kv-market-warning">
        {text(`此版本需要 Kivio ${chosen.manifest.minHostVersion} 或更高版本。请更新「${targetLabel}」上的 Kivio。`,
          `This version requires Kivio ${chosen.manifest.minHostVersion} or later. Update Kivio on ${targetLabel}.`)}
      </p>}
      {chosen.manifest.channel === 'community' && <p className="kv-market-warning">
        {text('社区插件首次安装后默认停用。启用前请核对下列能力，Hook 脚本和本地 MCP 可在目标设备上运行。', 'Community plugins start disabled. Review capabilities before enabling. Hooks and local MCP servers can run on the target device.')}
      </p>}
      {chosen.local?.status === 'failed' && !readOnly && chosen.manifest.compatible !== false && (
        <p className="kv-market-warning">{text('插件组件缺失，点击“重新配置”修复。', 'Some components are missing. Use Repair to restore them.')}</p>
      )}

      {chosen.manifest.details ? <PluginContents bundledDetails={chosen.manifest.details} version={chosen.manifest.version ?? chosen.manifest.details.version ?? chosen.manifest.revision}
        information={<>{sourceInfo}<dt>{text('示例', 'Example')}</dt><dd>{chosen.manifest.inputHint}</dd></>} /> : <>
      <section className="kv-market-block">
        <h2>{text('技能', 'Skills')} <small>{1 + chosen.manifest.skillIds.length}</small></h2>
        {chosen.manifest.skillIds.map((skill) => (
          <div key={skill} className="kv-market-component">
            <strong>{skill}</strong>
            <span>{skill === chosen.manifest.mainSkillId ? chosen.manifest.welcome : text('安装后即可使用', 'Available after installation')}</span>
          </div>
        ))}
        <div className="kv-market-component">
          <strong>{chosen.manifest.setupSkillId}</strong>
          <span>{text('检查 Kivio 接入，补齐运行环境并验证登录', 'Check the Kivio integration, fill in dependencies and verify sign-in')}</span>
        </div>
      </section>

      {chosen.manifest.checkCommand && (
        <section className="kv-market-block">
          <h2>{text('命令', 'Commands')} <small>1</small></h2>
          <div className="kv-market-component">
            <code>{chosen.manifest.checkCommand}</code>
            <span>{text('检查接入、配置和实际可用性', 'Check integration, configuration and readiness')}</span>
          </div>
        </section>
      )}

      <section className="kv-market-block">
        <h2>{text('信息', 'Information')}</h2>
        <dl className="kv-market-info">
          {sourceInfo}
          <dt>{text('示例', 'Example')}</dt><dd>{chosen.manifest.inputHint}</dd>
          <dt>{text('类别', 'Category')}</dt>
          <dd>{chosen.manifest.categoryIds.map((id) => snapshot.categories.find((c) => c.id === id)?.name ?? id).join(' · ')}</dd>
          <dt>{text('版本', 'Version')}</dt><dd className="kv-market-mono">{chosen.manifest.version ?? chosen.manifest.revision.slice(0, 10)}</dd>
          {chosen.manifest.repository && <>
            <dt>{text('网站', 'Website')}</dt>
            <dd>
              <IconButton
                size="xs"
                variant="ghost"
                label={`github.com/${chosen.manifest.repository}`}
                onClick={() => void api.openExternal(`https://github.com/${chosen.manifest.repository}`)}
              >
                <ExternalLink size={14} />
              </IconButton>
            </dd>
          </>}
        </dl>
      </section>
      </>}
    </div>
  )

  const packageDetail = chosenPackage && (
    <div className="kv-market-detail">
      <nav className="kv-market-crumbs" aria-label={text('位置', 'Breadcrumb')}>
        <button type="button" onClick={() => { selectPlugin(null) }}><ArrowLeft size={14} />{text('插件市场', 'Plugin marketplace')}</button>
        <span>/</span><span>{chosenPackage.name}</span>
      </nav>
      <div className="kv-market-detail-hero">
        <PluginIcon size="lg" src={packageIcon(chosenPackage)} />
        <header className="kv-market-detail-head">
          <h1>{chosenPackage.name}</h1>
          <div className="kv-market-detail-actions">
            <label className="kv-market-load">
              <span>{chosenPackage.enabled ? text('已加载', 'Loaded') : text('未加载', 'Not loaded')}</span>
              <Toggle checked={chosenPackage.enabled} ariaLabel={text(`加载 ${chosenPackage.name}`, `Load ${chosenPackage.name}`)}
                disabled={busyIds.has(packageKey(chosenPackage)) || (!chosenPackage.enabled && chosenPackage.diagnostics.length > 0)}
                onChange={enabled => void runTogglePackage(chosenPackage, enabled)} />
            </label>
            <Button size="sm" disabled={busyIds.has(packageKey(chosenPackage))} onClick={() => void removePackage(chosenPackage)}>{text('移除', 'Remove')}</Button>
          </div>
        </header>
        <p className="kv-market-summary">{chosenPackage.description}</p>
      </div>
      {chosenPackage.diagnostics.length > 0 && <section className="kv-market-block">
        <h2>{text('需要配置', 'Configuration needed')}</h2>
        <p className="kv-market-muted">{text('解决以下问题后即可启用插件。', 'Resolve these issues to enable the plugin.')}</p>
        {chosenPackage.diagnostics.map((message, i) => <p className="kv-market-error" key={i}>{message}</p>)}
      </section>}
      <PluginContents key={packageKey(chosenPackage)} packageId={chosenPackage.id} version={chosenPackage.version} information={<>
          <dt>{text('来源', 'Source')}</dt><dd>{chosenPackage.marketplace?.source ?? chosenPackage.source}</dd>
          {chosenPackage.marketplace && <><dt>{text('市场', 'Marketplace')}</dt><dd>{chosenPackage.marketplace.name}</dd></>}
          <dt>{text('格式', 'Format')}</dt><dd>{chosenPackage.format}</dd>
          {chosenPackage.revision && <><dt>{text('修订', 'Revision')}</dt><dd className="kv-market-mono">{chosenPackage.revision.slice(0, 10)}</dd></>}
          <dt>{text('使用范围', 'Scope')}</dt><dd>{text('个人 · 内置 Kivio Agent', 'Personal · Built-in Kivio Agent')}</dd>
        </>}>
        <p className="kv-market-summary">{text('启用会加载插件能力并允许执行 Hook 脚本；依赖需自行安装。', 'Enabling loads capabilities and permits hook scripts. Install dependencies separately.')}</p>
      </PluginContents>
    </div>
  )

  const catalogDetail = chosenEntry && <div className="kv-market-detail">
    <nav className="kv-market-crumbs" aria-label={text('位置', 'Breadcrumb')}>
      <button type="button" onClick={() => { selectPlugin(null) }}><ArrowLeft size={14} />{text('插件市场', 'Plugin marketplace')}</button>
      <span>/</span><span>{chosenEntry.entry.displayName}</span>
    </nav>
    <div className="kv-market-detail-hero">
      <PluginIcon size="lg" src={claudeMarketplaceIcon(chosenEntry.market.source, chosenEntry.entry.name)} />
      <header className="kv-market-detail-head"><h1>{chosenEntry.entry.displayName}</h1>
        <Button variant="primary" disabled={!!chosenEntry.entry.unavailableReason || busyIds.has(entryKey(chosenEntry.market, chosenEntry.entry))}
          onClick={() => void runInstallEntry(chosenEntry.market, chosenEntry.entry)}>
          {busyIds.has(entryKey(chosenEntry.market, chosenEntry.entry)) ? text('安装中…', 'Installing…') : text('安装', 'Install')}
        </Button>
      </header>
      <p className="kv-market-summary">{chosenEntry.entry.description}</p>
    </div>
    {chosenEntry.entry.unavailableReason && <p className="kv-market-warning">{chosenEntry.entry.unavailableReason}</p>}
    <PluginContents key={entryKey(chosenEntry.market, chosenEntry.entry)} marketplaceId={chosenEntry.market.id} plugin={chosenEntry.entry.name} version={chosenEntry.entry.version} information={<>
        <dt>{text('市场', 'Marketplace')}</dt><dd>{chosenEntry.market.name}</dd>
        <dt>{text('来源', 'Source')}</dt><dd>{chosenEntry.market.source}</dd>
        <dt>{text('使用范围', 'Scope')}</dt><dd>{text('个人 · 内置 Kivio Agent', 'Personal · Built-in Kivio Agent')}</dd>
      </>}>
      <p className="kv-market-summary">{text('安装后默认停用，可在详情中检查包含的能力并启用。依赖需自行安装。', 'Plugins start disabled. Review their capabilities and enable them after installation. Install dependencies separately.')}</p>
    </PluginContents>
  </div>

  return (
    <section className="kv-market" data-tauri-drag-region="false">
      <div
        ref={scroller}
        className="kv-market-scroll custom-scrollbar"
        onScroll={(e) => { if (!selected) viewState.scroll = e.currentTarget.scrollTop }}
      >
        {selected ? (
          packageDetail || catalogDetail || detail || (
            <div className="kv-market-empty">
              <p role="status">{loading || (canRetryCatalog && checking)
                ? text('正在读取插件…', 'Loading plugin…')
                : canRetryCatalog && checkError
                  ? text('未能更新插件目录，请检查网络后重试。', 'Could not update the catalog. Check your connection and try again.')
                  : text('找不到这个插件', 'Plugin not found')}</p>
              <div className="flex flex-wrap justify-center gap-2">
                <Button size="sm" onClick={() => { selectPlugin(null) }}>{text('返回插件', 'Back to plugins')}</Button>
                {canRetryCatalog && <Button size="sm" disabled={loading || checking} onClick={() => void checkMarketUpdates(true)}>
                  {text('检查更新', 'Check for updates')}
                </Button>}
              </div>
            </div>
          )
        ) : (
          <>
            <CenterHeader
              heading={heading ?? <h1>{text('插件市场', 'Plugin marketplace')}</h1>}
              actions={<>
                <SearchInput value={query} onChange={setQuery} clearLabel={text('清除搜索', 'Clear search')}
                  placeholder={text('搜索插件', 'Search plugins')} aria-label={text('搜索插件', 'Search plugins')} />
                <IconButton size="md" variant="ghost"
                  label={refreshLocal ? text('刷新', 'Refresh') : text('检查更新', 'Check for updates')}
                  disabled={loading || checking || !isTauriRuntime()}
                  onClick={() => void (refreshLocal ? refreshMarketInventory() : checkMarketUpdates(true))}>
                  <RefreshCw size={16} className={loading || checking ? 'animate-spin' : ''} />
                </IconButton>
                {!remoteId && <>
                  <IconButton size="md" variant="ghost" label={text('管理插件市场', 'Manage marketplaces')} disabled={!isTauriRuntime()} onClick={() => setMarketDialog('manage')}><Settings2 size={16} /></IconButton>
                  <AddMenuButton label={text('添加', 'Add')} disabled={!isTauriRuntime()} items={[
                    { key: 'marketplace', label: text('添加插件市场', 'Add marketplace'), icon: <Plus size={16} />, onSelect: () => setMarketDialog('add') },
                    { key: 'local', label: text('从本地目录导入', 'Import from a folder'), icon: <FolderOpen open size={16} />, onSelect: () => setImportKind('local') },
                    { key: 'git', label: text('从 Git 仓库导入', 'Import from Git'), icon: <GitBranch size={16} />, onSelect: () => setImportKind('git') },
                    { key: 'contribute', label: text('贡献插件', 'Contribute a plugin'), icon: <ExternalLink size={16} />, onSelect: contribute },
                  ]} />
                </>}
              </>}
            />

            {/* 已安装：图标 + 名称的快捷入口，公开与个人插件放在一起，不受搜索和范围切换影响。 */}
            {installed.length + ownPackages.length > 0 && (
              <section className="kv-market-installed">
                <h2>{text('已安装', 'Installed')}</h2>
                {installed.map((plugin) => (
                  <button type="button" key={plugin.manifest.id} className="kv-market-installed-item" title={plugin.manifest.name} aria-label={plugin.manifest.name}
                    onClick={() => { selectPlugin(plugin.manifest.id) }}>
                    <PluginIcon plugin={plugin} /><span>{plugin.manifest.name}</span>
                    {plugin.local?.updateAvailable && plugin.manifest.compatible !== false &&
                      <RefreshCw className="shrink-0" size={12} aria-label={text('有可用更新', 'Update available')} />}
                  </button>
                ))}
                {ownPackages.map(plugin => (
                  <button type="button" key={packageKey(plugin)} className="kv-market-installed-item" title={plugin.name} aria-label={plugin.name} onClick={() => openPackage(plugin)}>
                    <PluginIcon src={packageIcon(plugin)} /><span>{plugin.name}</span>
                  </button>
                ))}
              </section>
            )}

            <div className="kv-market-filters">
              <div className="kv-market-scope" role="tablist" aria-label={text('插件范围', 'Plugin scope')} data-tauri-drag-region="false">
                {scopes.map((value, index) => <button type="button" role="tab" key={value}
                  id={`market-tab-${value}`} aria-controls="market-list" aria-selected={scope === value} tabIndex={scope === value ? 0 : -1}
                  onClick={() => setScope(value)} onKeyDown={e => {
                    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight' || e.key === 'Home' || e.key === 'End') {
                      e.preventDefault()
                      const next = e.key === 'Home' ? 'public' : e.key === 'End' ? scopes[scopes.length - 1]
                        : scopes[(index + (e.key === 'ArrowRight' ? 1 : -1) + scopes.length) % scopes.length]
                      setScope(next)
                      document.getElementById(`market-tab-${next}`)?.focus()
                    }
                  }}>{scopeLabels[value]}</button>)}
              </div>
              {showDevice && <div className="max-w-48"><Select
                size="sm" ariaLabel={text('插件安装设备', 'Plugin device')}
                value={targetId ?? ''} triggerIcon={<MachineGlyph machine={target?.machine} />} triggerLabel={targetLabel}
                options={devices.map(entry => ({ value: entry.target.environmentId, label: deviceName(entry) }))}
                disabled={marketDeviceBusy(state)}
                onChange={id => {
                  if (scope === 'personal') setScope('public')
                  selectMarketDevice(id === primaryId && !isRemoteWebSession() ? null : id)
                }}
              /></div>}
              {scope !== 'personal' && isTauriRuntime() && <span className="kv-market-registry kv-market-muted" aria-live="polite"
                title={checkError || snapshot.registry?.publishedAt}>
                {registryStatus()}
              </span>}
            </div>

            {!isTauriRuntime() && <p className="kv-market-muted mb-4">{text('浏览器预览 · 请在 Kivio 桌面端安装和使用插件。', 'Browser preview · Install and use plugins in the Kivio desktop app.')}</p>}
            {(loadError || packageError || marketError) && (
              <div role="status" className="kv-market-warning mb-4">
                {text('部分插件暂时无法读取。', 'Some plugins could not be loaded.')} {loadError || packageError || marketError}
                <Button size="sm" onClick={() => void refreshMarketInventory()}>{text('重试', 'Retry')}</Button>
              </div>
            )}

            <div id="market-list" role="tabpanel" aria-labelledby={`market-tab-${scope}`}>
            {scope === 'personal' ? (
              <>
              {catalogSections.map(({ market, entries }) => renderSection(`market:${market.id}`, market.name, entries.map(entry => {
                const installedPackage = entryPackage(market, entry)
                const key = entryKey(market, entry)
                return marketRow(entry.name, <PluginIcon src={claudeMarketplaceIcon(market.source, entry.name)} />, entry.displayName, entry.description || entry.unavailableReason,
                  () => { if (installedPackage) openPackage(installedPackage); else selectPlugin(key) },
                  installedPackage ? moreButton(entry.displayName, () => openPackage(installedPackage))
                    : entry.unavailableReason ? <Button size="sm" onClick={() => { selectPlugin(key) }}>{text('查看原因', 'Details')}</Button>
                    : installButton(busyIds.has(key), () => void runInstallEntry(market, entry)))
              })))}
              {standalone.length > 0 && renderSection('standalone', text('个人插件', 'Personal plugins'), standalone.map(plugin =>
                marketRow(plugin.id, <PluginIcon src={packageIcon(plugin)} />, plugin.name, plugin.description, () => openPackage(plugin), moreButton(plugin.name, () => openPackage(plugin)))))}
              {!catalogSections.length && !standalone.length && <div className="kv-market-empty"><span className="kv-market-empty-icon" aria-hidden="true"><DefaultPluginIcon size={22} strokeWidth={1.75} /></span>
                <p>{query.trim() ? text('没有找到相关插件', 'No matching plugins') : text('添加你自己的插件', 'Add your own plugins')}</p>
                {!query.trim() && <Button size="sm" onClick={() => setMarketDialog('add')}>{text('添加插件市场', 'Add marketplace')}</Button>}
              </div>}
              </>
            ) : loading && !snapshot.plugins.length ? (
              <div className="kv-market-rows" aria-busy="true">{[0, 1, 2, 3].map((i) => <div key={i} className="kv-skeleton kv-market-skeleton" />)}</div>
            ) : !sections.length ? (
              <div className="kv-market-empty">
                <span className="kv-market-empty-icon" aria-hidden="true"><DefaultPluginIcon size={22} strokeWidth={1.75} /></span>
                <p>{query.trim() ? text('没有找到相关插件', 'No matching plugins') : text('暂无插件', 'No plugins yet')}</p>
                {scope === 'community' && !query.trim() && <Button size="sm" onClick={contribute}>
                  {text('贡献插件', 'Contribute a plugin')} <ExternalLink size={14} />
                </Button>}
                {query.trim() && <Button size="sm" onClick={() => setQuery('')}>{text('查看全部', 'Show all')}</Button>}
              </div>
            ) : sections.map((section) => renderSection(section.id, section.name, section.items.map((plugin) => {
              const open = () => { selectPlugin(plugin.manifest.id) }
              const status = statusText(plugin)
              return marketRow(plugin.manifest.id, <PluginIcon plugin={plugin} />, plugin.manifest.name, plugin.manifest.summary, open, <>
                {plugin.manifest.channel === 'community' && scope === 'public' && <span className="kv-market-status">{scopeLabels.community}</span>}
                {status && !plugin.local?.updateAvailable && <span className="kv-market-status">{status}</span>}
                {readOnly ? moreButton(plugin.manifest.name, open)
                  : plugin.manifest.compatible === false ? <Button size="sm" onClick={open}>{text('版本要求', 'Requirements')}</Button>
                  : plugin.local?.status === 'ready' && plugin.local.updateAvailable ? updateButton(plugin)
                  : plugin.local?.status === 'ready' ? moreButton(plugin.manifest.name, open)
                  : plugin.manifest.channel === 'community' ? <Button size="sm" onClick={open}>{text('查看', 'Details')}</Button>
                  : pluginAction(plugin) === 'install' ? installButton(busyIds.has(plugin.manifest.id), () => void runCatalogPlugin(plugin))
                  : primaryButton(plugin)}
              </>)
            })))}
            </div>
          </>
        )}
        {actionError && <ErrorNotice message={actionError} />}
      </div>
      {marketDialog && <MarketplaceDialog mode={marketDialog} zh={zh} onClose={() => setMarketDialog(null)} />}
      {importKind && <PluginImportDialog kind={importKind} zh={zh} onClose={() => setImportKind(null)} />}
    </section>
  )
}
