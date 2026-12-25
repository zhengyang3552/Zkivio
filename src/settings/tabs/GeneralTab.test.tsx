import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { AppearanceGroup, BehaviorGroup, PermissionsGroup } from './GeneralTab'
import { makeSettings } from './testFixtures'
import { i18n } from '../../components/i18n'

const t = i18n.zh

/**
 * 回归重点：
 *   1. 字号输入的「边打字不 clamp、失焦才 clamp」两段行为（commit 标志位）
 *   2. 两个 FontPicker 各写 uiFontFamily / uiFontMono（同类型，接错不报错）
 */
describe('AppearanceGroup', () => {
  type Props = Parameters<typeof AppearanceGroup>[0]
  function renderGroup(overrides: Partial<Props> = {}) {
    const props: Props = {
      settings: makeSettings({ theme: 'dark', uiFontFamily: 'Inter', uiFontMono: 'Menlo' }),
      t,
      lang: 'zh' as const,
      systemFonts: ['Inter', 'Menlo', 'Arial'],
      uiFontPxInput: '14',
      onUpdateSettings: vi.fn(),
      onUiFontPxInputChange: vi.fn(),
      onCommitUiFontPx: vi.fn(),
      ...overrides,
    }
    render(<AppearanceGroup {...props} />)
    return props
  }


  it('字号输入时 commit=false（边打字不 clamp）', async () => {
    const props = renderGroup()
    await userEvent.type(screen.getByDisplayValue('14'), '5')
    expect(props.onUiFontPxInputChange).toHaveBeenCalled()
    expect(props.onCommitUiFontPx).toHaveBeenCalledWith(expect.any(String), false)
  })

  it('字号失焦时 commit=true（此时才 clamp）', async () => {
    const props = renderGroup()
    const input = screen.getByDisplayValue('14')
    await userEvent.click(input)
    await userEvent.tab()
    expect(props.onCommitUiFontPx).toHaveBeenCalledWith('14', true)
  })

  it('两个字体选择器各自回显 uiFontFamily / uiFontMono（不串）', () => {
    renderGroup()
    expect(within(screen.getByText('界面字体').closest('.kv-row')!).getByRole('textbox')).toHaveValue('Inter')
    expect(within(screen.getByText('代码字体').closest('.kv-row')!).getByRole('textbox')).toHaveValue('Menlo')
  })
})

describe('BehaviorGroup', () => {
  type Props = Parameters<typeof BehaviorGroup>[0]
  function renderGroup(overrides: Partial<Props> = {}) {
    const props: Props = {
      settings: makeSettings(),
      t,
      lang: 'zh' as const,
      onUpdateSettings: vi.fn(),
      ...overrides,
    }
    render(<BehaviorGroup {...props} />)
    return props
  }

  afterEach(() => {
    delete document.documentElement.dataset.remoteWeb
    vi.unstubAllGlobals()
  })

  it('只在网页用户明确开启通知时请求浏览器授权，拒绝后保留站内提醒', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    const requestPermission = vi.fn().mockResolvedValue('denied')
    vi.stubGlobal('Notification', { permission: 'default', requestPermission })
    const props = renderGroup()
    expect(requestPermission).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('switch', { name: t.chatCompletionNotifications }))
    expect(requestPermission).toHaveBeenCalledTimes(1)
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ chatCompletionNotifications: true })
    expect(await screen.findByText(/网站设置.*站内未读提醒不受影响/)).toBeInTheDocument()
  })

  it('已开启提醒的新浏览器可以单独授权并在失败后重试', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    const requestPermission = vi.fn().mockRejectedValueOnce(new Error('blocked')).mockResolvedValue('granted')
    vi.stubGlobal('Notification', { permission: 'default', requestPermission })
    const props = renderGroup({ settings: makeSettings({ chatCompletionNotifications: true }) })
    expect(requestPermission).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button', { name: '允许通知' }))
    expect(await screen.findByText(/未能请求浏览器权限/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '允许通知' }))
    expect(await screen.findByText(/此浏览器只支持页面打开时提醒/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '允许通知' })).toBeNull()
    expect(props.onUpdateSettings).not.toHaveBeenCalled()
  })

  it('iPhone 普通标签页提示先添加到主屏幕，不触发权限弹窗', async () => {
    document.documentElement.dataset.remoteWeb = '1'
    const requestPermission = vi.fn()
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('iPhone')
    vi.stubGlobal('Notification', { permission: 'default', requestPermission })
    renderGroup()
    expect(screen.getByText(/添加到主屏幕/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('switch', { name: t.chatCompletionNotifications }))
    expect(requestPermission).not.toHaveBeenCalled()
    vi.restoreAllMocks()
  })

  it('桌面端开启通知不请求网页权限', async () => {
    const requestPermission = vi.fn()
    vi.stubGlobal('Notification', { permission: 'default', requestPermission })
    renderGroup()
    await userEvent.click(screen.getByRole('switch', { name: t.chatCompletionNotifications }))
    expect(requestPermission).not.toHaveBeenCalled()
  })

  it('对话设置显示运行中发送按键和回复完成通知', () => {
    renderGroup()
    expect(screen.getByRole('button', { name: t.chatRunningSubmitMode })).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: t.chatCompletionNotifications })).toBeInTheDocument()
    expect(screen.queryByRole('switch', { name: '自动重试' })).not.toBeInTheDocument()
    expect(screen.queryByText('重试次数')).not.toBeInTheDocument()
  })

  it('运行中发送按键默认排队，切换后写入 chat.runningSubmitMode', async () => {
    const onUpdateChat = vi.fn()
    renderGroup({ onUpdateChat })
    const trigger = screen.getByRole('button', { name: t.chatRunningSubmitMode })
    expect(trigger).toHaveTextContent(/Enter 排队/)
    await userEvent.click(trigger)
    await userEvent.click(screen.getByRole('option', { name: /^Enter 引导/ }))
    expect(onUpdateChat).toHaveBeenCalledWith({ runningSubmitMode: 'steer' })
  })

  it('开机自启开关写 launchAtStartup', async () => {
    const props = renderGroup()
    await userEvent.click(screen.getByRole('switch', { name: t.launchAtStartup }))
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ launchAtStartup: true })
  })

  it('启动后最小化到托盘开关写 launchMinimizedToTray', async () => {
    const props = renderGroup()
    const toggles = screen.getAllByRole('switch')
    await userEvent.click(toggles[1])
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ launchMinimizedToTray: true })
  })

  it('关闭时保持聊天窗口开关写 keepChatWindowAlive', async () => {
    const props = renderGroup()
    await userEvent.click(screen.getByRole('switch', { name: t.keepChatWindowAlive }))
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ keepChatWindowAlive: true })
  })

  it('回复完成通知默认关闭，可以开启', async () => {
    const props = renderGroup()
    const toggle = screen.getByRole('switch', { name: t.chatCompletionNotifications })
    expect(toggle).toHaveAttribute('aria-checked', 'false')
    await userEvent.click(toggle)
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ chatCompletionNotifications: true })
  })

  it('已开启的回复完成通知正确回显，可以关闭', async () => {
    const props = renderGroup({ settings: makeSettings({ chatCompletionNotifications: true }) })
    const toggle = screen.getByRole('switch', { name: t.chatCompletionNotifications })
    expect(toggle).toHaveAttribute('aria-checked', 'true')
    await userEvent.click(toggle)
    expect(props.onUpdateSettings).toHaveBeenCalledWith({ chatCompletionNotifications: false })
  })
})

describe('PermissionsGroup', () => {
  it('两项权限各自透传 target', async () => {
    const onOpenPermissionSettings = vi.fn()
    render(
      <PermissionsGroup
        t={t}
        permissionStatus={{ platform: 'macos', accessibility: false, screenRecording: true } as never}
        permissionsLoading={false}
        onOpenPermissionSettings={onOpenPermissionSettings}
        onRefreshPermissions={vi.fn()}
      />,
    )
    const opens = screen.getAllByRole('button', { name: t.openSystemSettings })
    await userEvent.click(opens[0])
    expect(onOpenPermissionSettings).toHaveBeenCalledWith('accessibility')
  })

  it('已授权的项不显示前往设置按钮', () => {
    render(
      <PermissionsGroup
        t={t}
        permissionStatus={{ platform: 'macos', accessibility: true, screenRecording: true } as never}
        permissionsLoading={false}
        onOpenPermissionSettings={vi.fn()}
        onRefreshPermissions={vi.fn()}
      />,
    )
    expect(screen.getAllByText(t.permissionGranted)).toHaveLength(2)
  })
})
