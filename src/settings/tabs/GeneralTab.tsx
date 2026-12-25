import { useEffect, useState } from 'react'
import { ArrowDown, ArrowUp, RefreshCw } from 'lucide-react'
import { Checkbox, Toggle, Select, Input, SettingRow, SettingsGroup, PermissionItem } from '../components'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { UI_FONT_PX_MIN, UI_FONT_PX_MAX } from '../uiFont'
import type { I18n, Lang } from '../../components/i18n'
import { api } from '../../api/tauri'
import { needsHomeScreen, pushPermissionChanged, supportsBrowserPush } from '../../api/browserPush'
import { isRemoteWebSession } from '../../api/remoteBridge'
import type { Settings as SettingsData, PermissionStatus, NetworkProxySettings, RunningSubmitMode, SidebarExtensionShortcutId } from '../../api/tauri'
import { getPlatform } from '../utils'
import {
  areSidebarExtensionShortcutsDefault,
  DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS,
  getSidebarExtensionShortcutMeta,
  resolveSidebarExtensionShortcuts,
  SIDEBAR_EXTENSION_SHORTCUT_CATALOG,
} from '../public/sidebarExtensions'

/**
 * 可搜索字体选择器：聚焦展开、输入过滤，每项以自身字体预览。界面字体/代码字体共用。
 * 原在 SettingsShell 模块作用域，只被外观设置使用，随之搬来。
 */
function FontPicker({ value, systemFonts, placeholder, defaultLabel, emptyText, onChange }: {
  value: string
  systemFonts: string[]
  placeholder: string
  defaultLabel: string
  emptyText: string
  onChange: (v: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState('')
  const q = query.trim().toLowerCase()
  const filtered = (q ? systemFonts.filter((f) => f.toLowerCase().includes(q)) : systemFonts).slice(0, 100)
  const select = (name: string) => {
    onChange(name)
    setOpen(false)
    setQuery('')
  }
  return (
    <div className="relative kv-ctl">
      <Input
        value={open ? query : (value || defaultLabel)}
        onChange={(v) => { setQuery(v); if (!open) setOpen(true) }}
        onFocus={() => { setQuery(''); setOpen(true) }}
        onBlur={() => window.setTimeout(() => setOpen(false), 120)}
        placeholder={placeholder}
      />
      {open && (
        <div className="custom-scrollbar absolute right-0 z-50 mt-1 max-h-64 w-full overflow-auto kv-menu">
          <button
            type="button"
            className={`kv-menu-row truncate hover:bg-[var(--theme-surface-hover)] ${value === '' ? 'font-semibold text-[var(--text)]' : 'text-[var(--text-muted)]'}`}
            onMouseDown={(e) => { e.preventDefault(); select('') }}
          >
            {defaultLabel}
          </button>
          {filtered.map((f) => (
            <button
              key={f}
              type="button"
              className={`kv-menu-row truncate hover:bg-[var(--theme-surface-hover)] ${value === f ? 'bg-[var(--theme-surface-active)] font-semibold text-[var(--text)]' : 'text-[var(--text-muted)]'}`}
              style={{ fontFamily: `"${f}"` }}
              onMouseDown={(e) => { e.preventDefault(); select(f) }}
            >
              {f}
            </button>
          ))}
          {filtered.length === 0 && (
            <div className="px-3 py-2 text-[12px] text-[var(--text-faint)]">{emptyText}</div>
          )}
        </div>
      )}
    </div>
  )
}

/** 界面：语言、界面字号、界面字体、代码字体。主题与材质由独立主题页管理。 */
export function AppearanceGroup({
  settings,
  t,
  lang,
  systemFonts,
  uiFontPxInput,
  onUpdateSettings,
  onUiFontPxInputChange,
  onCommitUiFontPx,
}: {
  settings: SettingsData
  t: I18n
  lang: Lang
  systemFonts: string[]
  uiFontPxInput: string
  onUpdateSettings: (updates: Partial<SettingsData>) => void
  onUiFontPxInputChange: (value: string) => void
  onCommitUiFontPx: (value: string, commit: boolean) => void
}) {
  return (
    <SettingsGroup title={lang === 'zh' ? '界面' : 'Interface'}>
        <SettingRow label={t.language}>
          <Select
            className="kv-ctl"
            value={settings.settingsLanguage || 'zh'}
            onChange={(v) => onUpdateSettings({ settingsLanguage: v as 'zh' | 'en' })}
            options={[
              { value: 'zh', label: '中文' },
              { value: 'en', label: 'English' },
            ]}
          />
        </SettingRow>
        <SettingRow
          label={lang === 'zh' ? '界面字号' : 'UI size'}
        >
          <div className="flex items-center gap-2">
            <Input
              type="number"
              value={uiFontPxInput}
              onChange={(v) => { onUiFontPxInputChange(v); onCommitUiFontPx(v, false) }}
              onBlur={() => onCommitUiFontPx(uiFontPxInput, true)}
              min={UI_FONT_PX_MIN}
              max={UI_FONT_PX_MAX}
              className="kv-ctl-num"
            />
            <span className="text-[12px] text-[var(--text-faint)]">px</span>
          </div>
        </SettingRow>
        <SettingRow
          label={lang === 'zh' ? '界面字体' : 'UI font'}
        >
          <FontPicker
            value={settings.uiFontFamily ?? ''}
            systemFonts={systemFonts}
            placeholder={lang === 'zh' ? '搜索字体…' : 'Search fonts…'}
            defaultLabel={lang === 'zh' ? '系统默认' : 'System default'}
            emptyText={lang === 'zh' ? '无匹配字体' : 'No matching fonts'}
            onChange={(v) => onUpdateSettings({ uiFontFamily: v })}
          />
        </SettingRow>
        <SettingRow
          label={lang === 'zh' ? '代码字体' : 'Code font'}
        >
          <FontPicker
            value={settings.uiFontMono ?? ''}
            systemFonts={systemFonts}
            placeholder={lang === 'zh' ? '搜索字体…' : 'Search fonts…'}
            defaultLabel={lang === 'zh' ? '系统默认' : 'System default'}
            emptyText={lang === 'zh' ? '无匹配字体' : 'No matching fonts'}
            onChange={(v) => onUpdateSettings({ uiFontMono: v })}
          />
        </SettingRow>
    </SettingsGroup>
  )
}

function browserPermission() {
  if (!isRemoteWebSession()) return null
  if (needsHomeScreen()) return 'addToHome'
  if (window.isSecureContext === false || typeof Notification === 'undefined'
    || typeof Notification.requestPermission !== 'function') return 'unavailable'
  return Notification.permission
}

/** 启动与窗口设置、对话完成通知。 */
export function BehaviorGroup({
  settings,
  t,
  lang,
  onUpdateSettings,
  onUpdateChat,
  hideStartupWindow = false,
}: {
  settings: SettingsData
  t: I18n
  lang: Lang
  onUpdateSettings: (updates: Partial<SettingsData>) => void
  onUpdateChat?: (updates: Partial<NonNullable<SettingsData['chat']>>) => void
  hideStartupWindow?: boolean
}) {
  const zh = lang === 'zh'
  const modKey = getPlatform() === 'macos' ? '⌘' : 'Ctrl'
  const runningSubmitMode: RunningSubmitMode = settings.chat?.runningSubmitMode === 'steer' ? 'steer' : 'queue'
  const updateRunningSubmitMode = (mode: RunningSubmitMode) => {
    if (onUpdateChat) {
      onUpdateChat({ runningSubmitMode: mode })
      return
    }
    onUpdateSettings({ chat: { ...settings.chat, runningSubmitMode: mode } })
  }
  const [permission, setPermission] = useState<ReturnType<typeof browserPermission> | 'failed'>(browserPermission)
  const [requesting, setRequesting] = useState(false)
  useEffect(() => {
    if (!isRemoteWebSession()) return
    const refresh = () => setPermission(browserPermission())
    window.addEventListener('focus', refresh)
    return () => window.removeEventListener('focus', refresh)
  }, [])

  // Browser permission is local. A denial must not disable the host's alerts on other clients.
  async function allowBrowser() {
    if (requesting || browserPermission() !== 'default') return
    setRequesting(true)
    try {
      setPermission(await Notification.requestPermission())
      window.dispatchEvent(new Event(pushPermissionChanged))
    } catch {
      setPermission('failed')
    } finally {
      setRequesting(false)
    }
  }

  const hint = permission === 'addToHome'
    ? (zh ? '请先从 Safari 分享菜单将 Kivio 添加到主屏幕，再从主屏幕打开并允许通知。' : 'In Safari, choose Share → Add to Home Screen. Open Kivio from the Home Screen to allow notifications.')
    : permission === 'denied'
    ? (zh ? '浏览器已阻止通知。可在网站设置中允许。' : 'Notifications are blocked. Allow them in your browser’s site settings.')
    : permission === 'unavailable'
      ? (zh ? '此页面无法发送系统通知，请使用支持通知的浏览器和 HTTPS。' : 'Use HTTPS and a browser that supports notifications.')
      : permission === 'failed'
        ? (zh ? '未能请求浏览器权限，请重试。' : 'Could not request browser permission. Try again.')
        : permission === 'granted'
          ? supportsBrowserPush()
            ? (zh ? '已允许浏览器通知。' : 'Browser notifications are allowed.')
            : (zh ? '此浏览器只支持页面打开时提醒。' : 'Keep this page open to receive notifications in this browser.')
          : (zh ? '需要允许浏览器通知。' : 'Allow notifications in this browser to receive alerts.')
  const description = permission === null ? t.chatCompletionNotificationsDesc
    : hint + (zh ? '站内未读提醒不受影响。' : ' Unread items still appear in your inbox.')

  return (
    <>
    {!hideStartupWindow && (
      <SettingsGroup title={lang === 'zh' ? '启动与窗口' : 'Startup & window'}>
        <SettingRow label={t.launchAtStartup}>
          <Toggle
            checked={settings.launchAtStartup}
            onChange={(v) => onUpdateSettings({ launchAtStartup: v })}
            ariaLabel={t.launchAtStartup}
          />
        </SettingRow>
        <SettingRow label={t.launchMinimizedToTray} description={t.launchMinimizedToTrayDesc}>
          <Toggle
            checked={settings.launchMinimizedToTray}
            onChange={(v) => onUpdateSettings({ launchMinimizedToTray: v })}
            ariaLabel={t.launchMinimizedToTray}
          />
        </SettingRow>
        <SettingRow label={t.keepChatWindowAlive} description={t.keepChatWindowAliveDesc}>
          <Toggle
            checked={settings.keepChatWindowAlive ?? false}
            onChange={(v) => onUpdateSettings({ keepChatWindowAlive: v })}
            ariaLabel={t.keepChatWindowAlive}
          />
        </SettingRow>
      </SettingsGroup>
    )}

    <SettingsGroup title={lang === 'zh' ? '对话' : 'Conversations'}>
      <SettingRow
        label={t.chatRunningSubmitMode}
        description={t.chatRunningSubmitModeDesc.replaceAll('{mod}', modKey)}
      >
        <Select
          className="kv-ctl"
          menuMinWidth={240}
          value={runningSubmitMode}
          onChange={(v) => updateRunningSubmitMode(v === 'steer' ? 'steer' : 'queue')}
          options={[
            { value: 'queue', label: t.chatRunningSubmitModeQueue.replaceAll('{mod}', modKey) },
            { value: 'steer', label: t.chatRunningSubmitModeSteer.replaceAll('{mod}', modKey) },
          ]}
        />
      </SettingRow>
      <SettingRow label={t.chatCompletionNotifications} description={description}>
        {settings.chatCompletionNotifications && (permission === 'default' || permission === 'failed') &&
          <Button size="sm" variant="ghost" disabled={requesting} onClick={() => void allowBrowser()}>
            {zh ? '允许通知' : 'Allow notifications'}
          </Button>}
        <Toggle
          checked={settings.chatCompletionNotifications}
          onChange={(v) => {
            if (v) void allowBrowser()
            onUpdateSettings({ chatCompletionNotifications: v })
          }}
          ariaLabel={t.chatCompletionNotifications}
        />
      </SettingRow>
    </SettingsGroup>
    </>
  )
}

/** macOS 权限：辅助功能 / 屏幕录制。仅 macOS 渲染，由 shell 判定后调用。 */
export function PermissionsGroup({
  t,
  permissionStatus,
  permissionsLoading,
  onOpenPermissionSettings,
  onRefreshPermissions,
}: {
  t: I18n
  permissionStatus: PermissionStatus
  permissionsLoading: boolean
  onOpenPermissionSettings: (target: 'accessibility' | 'screen-recording') => void
  onRefreshPermissions: () => void
}) {
  return (
    <SettingsGroup title={t.permissions}>
      <PermissionItem
        label={t.accessibilityPermission}
        granted={permissionStatus.accessibility}
        grantedText={t.permissionGranted}
        missingText={t.permissionMissing}
        actionLabel={t.openSystemSettings}
        onOpen={() => onOpenPermissionSettings('accessibility')}
      />
      <PermissionItem
        label={t.screenRecordingPermission}
        granted={permissionStatus.screenRecording}
        grantedText={t.permissionGranted}
        missingText={t.permissionMissing}
        actionLabel={t.openSystemSettings}
        onOpen={() => onOpenPermissionSettings('screen-recording')}
      />
      <div className="kv-row justify-end">
        <Button
          size="sm"
          onClick={onRefreshPermissions}
          disabled={permissionsLoading}
          data-tauri-drag-region="false"
        >
          <RefreshCw size={10} className={permissionsLoading ? 'animate-spin' : ''} />
          {t.refreshPermissions}
        </Button>
      </div>
    </SettingsGroup>
  )
}

const DEFAULT_NETWORK_PROXY: NetworkProxySettings = { mode: 'system', url: '', bypass: '' }
const PROXY_URL_PATTERN = /^(https?|socks5h?):\/\/[^\s/?#]+\/?$/i
export type CustomProxyDraft = Pick<NetworkProxySettings, 'url' | 'bypass'>

function isProxyAddressValid(address: string): boolean {
  const trimmed = address.trim()
  if (!PROXY_URL_PATTERN.test(trimmed)) return false
  try {
    return Boolean(new URL(trimmed).hostname)
  } catch {
    return false
  }
}

export function NetworkProxyGroup({
  settings,
  lang,
  customDraft,
  onCustomDraftChange,
  onUpdateSettings,
}: {
  settings: SettingsData
  lang: Lang
  customDraft: CustomProxyDraft | null
  onCustomDraftChange: (draft: CustomProxyDraft | null) => void
  onUpdateSettings: (updates: Partial<SettingsData>) => void
}) {
  const zh = lang === 'zh'
  const settingsProxy = settings.networkProxy ?? DEFAULT_NETWORK_PROXY
  const proxy: NetworkProxySettings = customDraft ? { mode: 'custom', ...customDraft } : settingsProxy
  const [testing, setTesting] = useState(false)
  const [result, setResult] = useState<{ key: string; text: string } | null>(null)
  const key = JSON.stringify(proxy)
  const custom = proxy.mode === 'custom'
  const urlInvalid = custom && !isProxyAddressValid(proxy.url)

  const changeMode = (mode: string) => {
    if (mode === proxy.mode) return
    if (mode === 'custom') {
      onCustomDraftChange({ url: settingsProxy.url, bypass: settingsProxy.bypass })
    } else if (mode === 'system' || mode === 'none') {
      onCustomDraftChange(null)
      if (mode !== settingsProxy.mode) onUpdateSettings({ networkProxy: { ...settingsProxy, mode } })
    }
  }

  const save = () => {
    onUpdateSettings({ networkProxy: proxy })
    onCustomDraftChange(null)
  }

  const test = async () => {
    setTesting(true)
    setResult(null)
    try {
      const outcome = await api.networkProxyTest(proxy)
      setResult({ key, text: zh ? `连接成功 · ${outcome.latencyMs} ms` : `Connected · ${outcome.latencyMs} ms` })
    } catch (error) {
      notifyError(`${zh ? '代理测试失败' : 'Proxy test failed'}: ${error instanceof Error ? error.message : String(error)}`)
    } finally {
      setTesting(false)
    }
  }

  return (
    <SettingsGroup
      title={zh ? '网络代理' : 'Network proxy'}
      description={zh
        ? 'Kivio 的网络请求、外部 CLI 和 MCP 进程默认使用此设置。供应商可在「请求配置」中设为直连。自定义代理始终绕过本机回环地址。Windows 上的网页内容（图片、预览）需重启 Kivio 后生效。'
        : 'Kivio network requests, external CLIs and MCP processes follow this setting by default. A provider can connect directly via Request settings. Custom proxies always bypass loopback addresses. On Windows, changes to web content (images and previews) take effect after restarting Kivio.'}
    >
      <SettingRow label={zh ? '代理模式' : 'Proxy mode'}>
        <Select
          className="kv-ctl"
          ariaLabel={zh ? '代理模式' : 'Proxy mode'}
          value={proxy.mode}
          onChange={changeMode}
          options={[
            { value: 'system', label: zh ? '系统代理' : 'System proxy' },
            { value: 'none', label: zh ? '不使用代理' : 'No proxy' },
            { value: 'custom', label: zh ? '自定义代理' : 'Custom proxy' },
          ]}
        />
      </SettingRow>
      {custom && (
        <>
          <SettingRow
            label={zh ? '代理地址' : 'Proxy address'}
            description={zh
              ? '支持 http、https、socks5、socks5h，可写账号密码，如 socks5://user:pass@127.0.0.1:1080'
              : 'http, https, socks5 or socks5h, optionally with credentials, e.g. socks5://user:pass@127.0.0.1:1080'}
          >
            <div className="flex flex-col items-end gap-1">
              <Input
                className="kv-ctl"
                mono
                aria-label={zh ? '代理地址' : 'Proxy address'}
                aria-invalid={urlInvalid}
                value={proxy.url}
                onChange={(url) => onCustomDraftChange({ url, bypass: proxy.bypass })}
                placeholder="http://127.0.0.1:7890"
              />
              {urlInvalid && proxy.url.trim() !== '' && (
                <span className="text-[12px] text-[var(--danger)]" role="status">
                  {zh ? '格式应为 协议://主机:端口' : 'Expected scheme://host:port'}
                </span>
              )}
            </div>
          </SettingRow>
          <SettingRow
            label={zh ? '不走代理的地址' : 'Bypass list'}
            description={zh ? '逗号分隔，如 *.corp.local, 192.168.0.0/16。本机地址无需填写。' : 'Comma separated, e.g. *.corp.local, 192.168.0.0/16. Local addresses are always bypassed.'}
          >
            <Input
              className="kv-ctl"
              mono
              aria-label={zh ? '不走代理的地址' : 'Bypass list'}
              value={proxy.bypass}
              onChange={(bypass) => onCustomDraftChange({ url: proxy.url, bypass })}
              placeholder="*.corp.local"
            />
          </SettingRow>
        </>
      )}
      <SettingRow
        label={zh ? '测试连接' : 'Test connection'}
        description={zh ? '用当前填写的设置（无需先保存）访问外网一次。' : 'Reaches the internet once with the settings above, saved or not.'}
      >
        <div className="flex items-center gap-2">
          {result?.key === key && <span className="text-[12px] text-[var(--text-muted)]" role="status">{result.text}</span>}
          <Button size="sm" onClick={() => void test()} disabled={testing || urlInvalid} data-tauri-drag-region="false">
            <RefreshCw size={10} className={testing ? 'animate-spin' : ''} />
            {testing ? (zh ? '测试中…' : 'Testing…') : (zh ? '测试' : 'Test')}
          </Button>
        </div>
      </SettingRow>
      {customDraft && (
        <SettingRow label={zh ? '应用代理' : 'Apply proxy'}>
          <Button size="sm" onClick={save} disabled={urlInvalid}>
            {zh ? '保存代理' : 'Save proxy'}
          </Button>
        </SettingRow>
      )}
    </SettingsGroup>
  )
}

/** 侧边栏「扩展」快捷入口自定义（显示项与排序），放在基础设置「其他」分组中。 */
export function SidebarExtensionShortcutsRow({
  settings,
  t,
  lang,
  onUpdateSettings,
}: {
  settings: SettingsData
  t: I18n
  lang: Lang
  onUpdateSettings: (updates: Partial<SettingsData>) => void
}) {
  const zh = lang === 'zh'
  const enabledIds = resolveSidebarExtensionShortcuts(settings.sidebarExtensionShortcuts)
  const enabledSet = new Set(enabledIds)
  const isDefault = areSidebarExtensionShortcutsDefault(enabledIds)

  const orderedItems = [
    ...enabledIds
      .map((id) => getSidebarExtensionShortcutMeta(id))
      .filter((item): item is NonNullable<typeof item> => Boolean(item)),
    ...SIDEBAR_EXTENSION_SHORTCUT_CATALOG.filter((item) => !enabledSet.has(item.id)),
  ]

  const commit = (next: SidebarExtensionShortcutId[]) => {
    onUpdateSettings({ sidebarExtensionShortcuts: next })
  }

  const toggleItem = (id: SidebarExtensionShortcutId, checked: boolean) => {
    if (checked) {
      if (enabledSet.has(id)) return
      commit([...enabledIds, id])
    } else {
      commit(enabledIds.filter((item) => item !== id))
    }
  }

  const moveItem = (id: SidebarExtensionShortcutId, direction: -1 | 1) => {
    const index = enabledIds.indexOf(id)
    const target = index + direction
    if (index < 0 || target < 0 || target >= enabledIds.length) return
    const next = [...enabledIds]
    ;[next[index], next[target]] = [next[target], next[index]]
    commit(next)
  }

  return (
    <SettingRow
      stack
      label={
        <div className="flex items-center justify-between gap-3">
          <span>{zh ? '侧边栏「扩展」快捷入口' : 'Sidebar “Extensions” shortcuts'}</span>
          {!isDefault && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => commit([...DEFAULT_SIDEBAR_EXTENSION_SHORTCUTS])}
              data-tauri-drag-region="false"
            >
              {zh ? '恢复默认' : 'Reset'}
            </Button>
          )}
        </div>
      }
      description={zh
        ? '自定义左侧边栏「扩展」分组内显示的快捷入口与顺序。助手已移至「设置 → Agent → 助手」，也可在此重新固定到侧边栏。'
        : 'Choose which shortcuts appear under “Extensions” in the sidebar and reorder them. Assistants now lives in Settings → Agent → Assistants and can be pinned back here.'}
    >
      <div className="mt-2 space-y-1.5" role="group" aria-label={zh ? '侧边栏扩展快捷入口' : 'Sidebar extension shortcuts'}>
        {orderedItems.map((item) => {
          const enabled = enabledSet.has(item.id)
          const enabledIndex = enabled ? enabledIds.indexOf(item.id) : -1
          const Icon = item.icon
          const label = item.label(t)
          return (
            <div
              key={item.id}
              className="flex items-center justify-between gap-2 rounded-lg border border-[var(--divider)] px-2.5 py-1.5"
            >
              <Checkbox
                className="min-w-0 flex-1"
                checked={enabled}
                onChange={(checked) => toggleItem(item.id, checked)}
                ariaLabel={label}
              >
                <span className="flex min-w-0 flex-1 items-center gap-2.5">
                  <span className={`flex h-4 w-4 shrink-0 items-center justify-center ${enabled ? 'text-[var(--text-muted)]' : 'text-[var(--text-faint)]'}`}>
                    <Icon size={15} strokeWidth={1.75} />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className={`block truncate text-[13px] ${enabled ? 'font-medium text-[var(--text)]' : 'text-[var(--text-muted)]'}`}>
                      {label}
                    </span>
                    <span className="block truncate text-[11.5px] text-[var(--text-faint)]">
                      {item.description(lang)}
                    </span>
                  </span>
                </span>
              </Checkbox>
              {enabled && enabledIds.length > 1 && (
                <div className="flex shrink-0 items-center gap-0.5">
                  <IconButton
                    size="sm"
                    variant="ghost"
                    disabled={enabledIndex <= 0}
                    onClick={() => moveItem(item.id, -1)}
                    label={zh ? `上移 ${label}` : `Move ${label} up`}
                    title={zh ? '上移' : 'Move up'}
                  >
                    <ArrowUp size={13} strokeWidth={2} />
                  </IconButton>
                  <IconButton
                    size="sm"
                    variant="ghost"
                    disabled={enabledIndex < 0 || enabledIndex >= enabledIds.length - 1}
                    onClick={() => moveItem(item.id, 1)}
                    label={zh ? `下移 ${label}` : `Move ${label} down`}
                    title={zh ? '下移' : 'Move down'}
                  >
                    <ArrowDown size={13} strokeWidth={2} />
                  </IconButton>
                </div>
              )}
            </div>
          )
        })}
        {enabledIds.length === 0 && (
          <p className="pt-0.5 text-[12px] text-[var(--text-faint)]" role="status">
            {zh
              ? '已隐藏侧边栏「扩展」分组，勾选任意一项即可重新显示。'
              : 'The sidebar “Extensions” group is hidden. Enable any shortcut to show it again.'}
          </p>
        )}
      </div>
    </SettingRow>
  )
}
