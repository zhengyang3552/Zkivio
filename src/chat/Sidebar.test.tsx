import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { StrictMode, useState } from 'react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { getSettingsCached, subscribeSettings } from '../api/settingsCache'
import { chatApi } from './api'
import * as chatApiModule from './api'
import { api, type UpdateInfo } from '../api/tauri'
import * as dialogs from '../components/dialogQueue'
import * as nativeDialog from '@tauri-apps/plugin-dialog'
import { emit } from '@tauri-apps/api/event'
import { mockIPC } from '@tauri-apps/api/mocks'
import { AppNoticeHost } from '../components/AppNotice'
import { dismissNotice, getNotices } from '../components/appNoticeStore'
import { Sidebar, type SidebarProps } from './Sidebar'
import { selectEnvironmentView } from '../api/environmentView'
import {
  getSharedEnvironmentRegistry,
  isListScrolling,
  normalizeShellSnapshot,
  resetScrollIdleForTest,
  setListScrolling,
} from '../environment-runtime/public/index'
import * as sidebarDevices from './devices/useSidebarDevices'
import type { ChatProject, Conversation, ConversationListItem } from './types'

vi.mock('../api/settingsCache', () => ({
  getSettingsCached: vi.fn().mockResolvedValue({ chat: {} }),
  peekSettingsSnapshot: vi.fn(() => null),
  subscribeSettings: vi.fn(() => () => {}),
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))

const project1: ChatProject = {
  id: 'project-1',
  name: '项目1',
  created_at: 1,
  updated_at: 1,
}

const project2: ChatProject = {
  id: 'project-2',
  name: '项目2',
  created_at: 2,
  updated_at: 2,
}

function conversation(id: string, title: string, project: ChatProject): ConversationListItem {
  return {
    id,
    title,
    preview: '',
    provider_id: 'provider',
    model: 'model',
    message_count: 1,
    created_at: 1,
    updated_at: 1,
    folder: project.name,
    project_id: project.id,
  }
}

afterEach(() => {
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  window.localStorage.removeItem('kivio-chat-sidebar-tab')
  act(() => getNotices().forEach(notice => dismissNotice(notice.id)))
})

beforeEach(() => {
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  window.localStorage.removeItem('kivio-chat-sidebar-tab')
  vi.spyOn(api, 'checkUpdate').mockResolvedValue({ available: false })
  vi.spyOn(api, 'onUpdateAvailable').mockResolvedValue(() => {})
  vi.mocked(getSettingsCached).mockResolvedValue({ chat: {} } as Awaited<ReturnType<typeof getSettingsCached>>)
})

describe('Sidebar conversation navigation', () => {
  it('selects a conversation in another project without first opening that project new-chat view', async () => {
    const user = userEvent.setup()
    const target = conversation('conversation-2b', '项目2第二个对话', project2)
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1, project2])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockResolvedValue([
      conversation('conversation-1', '项目1对话', project1),
      conversation('conversation-2a', '项目2第一个对话', project2),
      target,
    ])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})

    const onSelectProject = vi.fn()
    const onSelectConversation = vi.fn()
    render(
      <Sidebar
        lang="zh"
        currentConversationId="conversation-1"
        selectedProject={project1}
        onSelectProject={onSelectProject}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={onSelectConversation}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    await user.click(await screen.findByRole('button', { name: '项目', current: false }))
    await user.click(await screen.findByRole('button', { name: target.title }))

    expect(onSelectProject).not.toHaveBeenCalled()
    expect(onSelectConversation).toHaveBeenCalledOnce()
    expect(onSelectConversation).toHaveBeenCalledWith(
      target.id,
      target,
      { project: project2, set: null },
    )
    await waitFor(() => expect(chatApi.getConversations).toHaveBeenCalled())
  })

  it('opens the only conversation in another project on the first click', async () => {
    const user = userEvent.setup()
    const onlyConversation = conversation('conversation-only', '项目2唯一对话', project2)
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1, project2])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockResolvedValue([
      conversation('conversation-1', '项目1对话', project1),
      onlyConversation,
    ])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})

    const onSelectProject = vi.fn()
    const onSelectConversation = vi.fn()
    render(
      <Sidebar
        lang="zh"
        currentConversationId="conversation-1"
        selectedProject={project1}
        onSelectProject={onSelectProject}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={onSelectConversation}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    await user.click(await screen.findByRole('button', { name: '项目', current: false }))
    await user.click(await screen.findByRole('button', { name: onlyConversation.title }))

    expect(onSelectProject).not.toHaveBeenCalled()
    expect(onSelectConversation).toHaveBeenCalledOnce()
    expect(onSelectConversation).toHaveBeenCalledWith(
      onlyConversation.id,
      onlyConversation,
      { project: project2, set: null },
    )
  })
})

describe('Sidebar pin while generating', () => {
  it('pins a generating conversation immediately even when the optimistic row is showing', async () => {
    const user = userEvent.setup()
    const running = conversation('conversation-run', 'desktop-cc-gui', project1)
    let persistPinned = false
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockImplementation(async () => [
      { ...running, pinned: persistPinned },
    ])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    vi.spyOn(chatApi, 'updateConversation').mockImplementation(async (_id, updates) => {
      persistPinned = Boolean(updates.pinned)
      return { id: running.id } as Conversation
    })

    render(
      <Sidebar
        lang="zh"
        currentConversationId={running.id}
        generatingConversationIds={new Set([running.id])}
        optimisticConversations={[{ ...running, pinned: false }]}
        selectedProject={project1}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    await user.click(await screen.findByRole('button', { name: '置顶聊天', hidden: true }))

    expect(await screen.findByRole('button', { name: '取消置顶' })).toBeInTheDocument()
    expect(chatApi.updateConversation).toHaveBeenCalledWith(running.id, { pinned: true })
  })

  it('never leaks a running Bot conversation into Recent while generating', async () => {
    const botHome: ConversationListItem = {
      ...conversation('conv_bot_home', '日常全能助理', project1),
      bot_id: 'bot_1',
      botId: 'bot_1',
    }
    const normalChat = conversation('conv_normal', '普通工作对话', project1)
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getSidebarConversations').mockResolvedValue({
      conversations: [botHome, normalChat],
      delegatedParents: {},
    })
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})

    // Even if an optimistic entry arrives without bot_id while generating, real.bot_id keeps it out of Recent
    const strippedOptimistic: ConversationListItem = {
      ...botHome,
      bot_id: undefined,
      botId: undefined,
    }

    render(
      <Sidebar
        lang="zh"
        currentConversationId={botHome.id}
        generatingConversationIds={new Set([botHome.id])}
        optimisticConversations={[strippedOptimistic]}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    expect(await screen.findByText('普通工作对话')).toBeInTheDocument()
    expect(screen.queryByText('日常全能助理')).not.toBeInTheDocument()
  })
})

describe('Sidebar open archived conversation', () => {
  it('keeps the open conversation visible when the list omitted it as archived', async () => {
    const open = conversation('conversation-open', '交给你一个任务，使用浏览器已经登录', project1)
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockResolvedValue([
      conversation('conversation-other', '其他对话', project1),
    ])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})

    render(
      <Sidebar
        lang="zh"
        currentConversationId={open.id}
        openConversation={open}
        selectedProject={null}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    expect(await screen.findByRole('button', { name: /交给你一个任务/ })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /其他对话/ })).toBeInTheDocument()
  })
})

describe('Sidebar delegated conversations', () => {
  it('highlights an older parent without adding the selected or running children to the list', async () => {
    const parent = conversation('root', '父对话', project1)
    const child = conversation('worker', '正在打开的子对话', project1)
    const running = conversation('running-worker', '后台运行的子对话', project1)
    const ordinary = conversation('ordinary', '普通对话', project1)
    vi.stubGlobal('__TAURI_INTERNALS__', {})
    vi.stubGlobal('__TAURI_EVENT_PLUGIN_INTERNALS__', {})
    mockIPC(cmd => cmd === 'chat_get_pending_delegation_parents' ? [parent.id] : undefined, { shouldMockEvents: true })
    vi.spyOn(chatApi, 'getSidebarConversations').mockResolvedValue({
      conversations: [ordinary],
      delegatedParents: { [child.id]: parent, [running.id]: parent },
    })
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})

    const sidebar = (generating: Set<string>, waits?: SidebarProps['waitingConversations']) => (
      <Sidebar
        lang="zh"
        currentConversationId={child.id}
        openConversation={child}
        optimisticConversations={[running]}
        generatingConversationIds={generating}
        waitingConversations={waits}
        onSelectProject={vi.fn()}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />
    )
    const pane = render(sidebar(new Set([running.id])))
    const row = await screen.findByRole('button', { name: parent.title })
    expect(row.closest('.kv-conv-row')).toHaveClass('is-active')
    expect(screen.getByRole('button', { name: ordinary.title })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: child.title })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: running.title })).not.toBeInTheDocument()
    expect(await screen.findByRole('status', { name: 'Waiting' })).toBeVisible()
    expect(row).toHaveAccessibleDescription('Waiting')
    expect(screen.getByRole('button', { name: ordinary.title })).not.toHaveAccessibleDescription('Waiting')
    await act(() => emit('chat-delegation-changed', []))
    expect(screen.queryByRole('status', { name: 'Waiting' })).toBeNull()
    await act(() => emit('chat-delegation-changed', [child.id]))
    expect(row).toHaveAccessibleDescription('Waiting')
    pane.rerender(sidebar(new Set([parent.id])))
    expect(screen.getByRole('status', { name: 'Generating' })).toBeVisible()
    pane.rerender(sidebar(new Set([parent.id]), new Map([[parent.id, 'approval']])))
    expect(row).toHaveAccessibleDescription('Approve')
    pane.unmount()
  })

  it('drops and clears an open or running delegated child when its parent is archived', async () => {
    const user = userEvent.setup()
    const parent = conversation('root', '父对话', project1)
    const child = conversation('worker', '打开的子对话', project1)
    const running = conversation('running-worker', '运行中的子对话', project1)
    const ordinary = conversation('ordinary', '普通对话', project1)
    let archived = false
    vi.spyOn(chatApi, 'getSidebarConversations').mockImplementation(async () => ({
      conversations: archived ? [ordinary] : [parent, ordinary],
      delegatedParents: archived ? {} : { [child.id]: parent, [running.id]: parent },
    }))
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    vi.spyOn(chatApi, 'updateConversation').mockImplementation(async (id, patch) => {
      if (id === parent.id && patch.archived) archived = true
      return { ...parent, archived: true } as never
    })
    const onConversationDeleted = vi.fn()
    const onForceDropConversation = vi.fn()

    function Harness() {
      const [currentId, setCurrentId] = useState<string | undefined>(child.id)
      const [openConv, setOpenConv] = useState<ConversationListItem | null>(child)
      const [optimistic, setOptimistic] = useState<ConversationListItem[]>([running])
      const [generating, setGenerating] = useState<Set<string>>(() => new Set([running.id]))
      return (
        <Sidebar
          lang="zh"
          currentConversationId={currentId}
          openConversation={openConv}
          optimisticConversations={optimistic}
          generatingConversationIds={generating}
          onSelectProject={vi.fn()}
          onSelectSet={vi.fn()}
          onSelectConversation={vi.fn()}
          onConversationDeleted={(id) => {
            onConversationDeleted(id)
            setCurrentId(undefined)
            setOpenConv(null)
          }}
          onForceDropConversation={(id) => {
            onForceDropConversation(id)
            setOptimistic((items) => items.filter((item) => item.id !== id))
            setGenerating((prev) => {
              const next = new Set(prev)
              next.delete(id)
              return next
            })
          }}
          onNewConversation={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenExtensionsItem={vi.fn()}
          onSelectLang={vi.fn()}
          onOpenUsage={vi.fn()}
          collapsed={false}
          onToggleCollapsed={vi.fn()}
          refreshKey={0}
          searchOpen={false}
          onSearchOpenChange={vi.fn()}
        />
      )
    }

    render(<Harness />)

    const row = (await screen.findByRole('button', { name: parent.title })).closest('.kv-conv-row') as HTMLElement
    await user.click(within(row).getByRole('button', { name: '归档' }))

    await waitFor(() => {
      expect(screen.queryByRole('button', { name: parent.title })).not.toBeInTheDocument()
    })
    expect(onConversationDeleted).toHaveBeenCalledWith(child.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(parent.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(child.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(running.id)
    expect(screen.queryByRole('button', { name: child.title })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: running.title })).not.toBeInTheDocument()
  })

  it('drops and clears an open delegated child when its parent is deleted from the sidebar', async () => {
    const user = userEvent.setup()
    const parent = conversation('root', '父对话', project1)
    const child = conversation('worker', '打开的子对话', project1)
    const running = conversation('running-worker', '运行中的子对话', project1)
    const ordinary = conversation('ordinary', '普通对话', project1)
    let deleted = false
    vi.spyOn(dialogs, 'confirmDialog').mockResolvedValue(true)
    vi.spyOn(chatApi, 'getSidebarConversations').mockImplementation(async () => ({
      conversations: deleted ? [ordinary] : [parent, ordinary],
      delegatedParents: deleted ? {} : { [child.id]: parent, [running.id]: parent },
    }))
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    vi.spyOn(chatApi, 'deleteConversation').mockImplementation(async (id) => {
      if (id === parent.id) deleted = true
      return []
    })
    const onConversationDeleted = vi.fn()
    const onForceDropConversation = vi.fn()

    function Harness() {
      const [currentId, setCurrentId] = useState<string | undefined>(child.id)
      const [openConv, setOpenConv] = useState<ConversationListItem | null>(child)
      const [optimistic, setOptimistic] = useState<ConversationListItem[]>([running])
      const [generating, setGenerating] = useState<Set<string>>(() => new Set([running.id]))
      return (
        <Sidebar
          lang="zh"
          currentConversationId={currentId}
          openConversation={openConv}
          optimisticConversations={optimistic}
          generatingConversationIds={generating}
          onSelectProject={vi.fn()}
          onSelectSet={vi.fn()}
          onSelectConversation={vi.fn()}
          onConversationDeleted={(id) => {
            onConversationDeleted(id)
            setCurrentId(undefined)
            setOpenConv(null)
          }}
          onForceDropConversation={(id) => {
            onForceDropConversation(id)
            setOptimistic((items) => items.filter((item) => item.id !== id))
            setGenerating((prev) => {
              const next = new Set(prev)
              next.delete(id)
              return next
            })
          }}
          onNewConversation={vi.fn()}
          onOpenSettings={vi.fn()}
          onOpenExtensionsItem={vi.fn()}
          onSelectLang={vi.fn()}
          onOpenUsage={vi.fn()}
          collapsed={false}
          onToggleCollapsed={vi.fn()}
          refreshKey={0}
          searchOpen={false}
          onSearchOpenChange={vi.fn()}
        />
      )
    }

    render(<Harness />)

    const parentBtn = await screen.findByRole('button', { name: parent.title })
    await user.pointer({ keys: '[MouseRight]', target: parentBtn })
    await user.click(await screen.findByRole('menuitem', { name: '删除' }))

    await waitFor(() => {
      expect(screen.queryByRole('button', { name: parent.title })).not.toBeInTheDocument()
    })
    expect(onConversationDeleted).toHaveBeenCalledWith(child.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(parent.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(child.id)
    expect(onForceDropConversation).toHaveBeenCalledWith(running.id)
    expect(screen.queryByRole('button', { name: child.title })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: running.title })).not.toBeInTheDocument()
  })
})

describe('Sidebar archive race', () => {
  it('does not flash an archived row back when a refresh races persist', async () => {
    const user = userEvent.setup()
    const leaving = conversation('conversation-archive', '要归档的对话', project1)
    const staying = conversation('conversation-keep', '留下的对话', project1)
    let persisted = false
    let releasePersist!: () => void
    const persistGate = new Promise<void>((resolve) => {
      releasePersist = resolve
    })

    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockImplementation(async () => (
      persisted ? [staying] : [leaving, staying]
    ))
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    vi.spyOn(chatApi, 'updateConversation').mockImplementation(async () => {
      await persistGate
      persisted = true
      return { id: leaving.id } as Conversation
    })

    const onConversationDeleted = vi.fn()
    const { rerender } = render(
      <Sidebar
        lang="zh"
        currentConversationId={leaving.id}
        selectedProject={project1}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onConversationDeleted={onConversationDeleted}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    await screen.findByRole('button', { name: /要归档的对话/ })
    await user.click(screen.getAllByRole('button', { name: '归档' })[0])
    expect(onConversationDeleted).toHaveBeenCalledWith(leaving.id)
    expect(screen.queryByRole('button', { name: /要归档的对话/ })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /留下的对话/ })).toBeInTheDocument()

    rerender(
      <Sidebar
        lang="zh"
        currentConversationId={undefined}
        selectedProject={project1}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onConversationDeleted={onConversationDeleted}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={false}
        onToggleCollapsed={vi.fn()}
        refreshKey={1}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )

    await waitFor(() => expect(vi.mocked(chatApi.getConversations).mock.calls.length).toBeGreaterThan(1))
    expect(screen.queryByRole('button', { name: /要归档的对话/ })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /留下的对话/ })).toBeInTheDocument()

    releasePersist()
    await waitFor(() => expect(persisted).toBe(true))
    expect(screen.queryByRole('button', { name: /要归档的对话/ })).not.toBeInTheDocument()
  })
})

describe('Sidebar resize handle', () => {
  function renderSidebar(onWidthChange: (width: number) => void, collapsed = false) {
    return render(
      <Sidebar
        lang="zh"
        selectedProject={null}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed={collapsed}
        onToggleCollapsed={vi.fn()}
        width={240}
        onWidthChange={onWidthChange}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )
  }

  beforeEach(() => {
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversations').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
  })

  it('shows a drag handle when expanded and hides it when collapsed', async () => {
    const { container, rerender } = renderSidebar(vi.fn())
    await waitFor(() => expect(chatApi.getConversations).toHaveBeenCalled())
    expect(container.querySelector('.chat-sidebar-resize')).toBeTruthy()

    rerender(
      <Sidebar
        lang="zh"
        selectedProject={null}
        onSelectProject={vi.fn()}
        selectedSet={null}
        onSelectSet={vi.fn()}
        onSelectConversation={vi.fn()}
        onNewConversation={vi.fn()}
        onOpenSettings={vi.fn()}
        onOpenExtensionsItem={vi.fn()}
        onSelectLang={vi.fn()}
        onOpenUsage={vi.fn()}
        collapsed
        onToggleCollapsed={vi.fn()}
        width={240}
        refreshKey={0}
        searchOpen={false}
        onSearchOpenChange={vi.fn()}
      />,
    )
    expect(container.querySelector('.chat-sidebar-resize')).toBeNull()
  })
})


describe('Sidebar refresh lifecycle', () => {
  function setup() {
    const reads = vi.spyOn(chatApi, 'getConversations').mockResolvedValue([])
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1, project2])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    const noop = () => {}
    const props: SidebarProps = {
      lang: 'zh', currentConversationId: undefined, selectedProject: null, selectedSet: null,
      onSelectProject: noop, onSelectSet: noop, onSelectConversation: noop,
      onNewConversation: noop, onOpenSettings: noop, onOpenExtensionsItem: noop,
      onSelectLang: noop, onOpenUsage: noop, collapsed: false, onToggleCollapsed: noop,
      refreshKey: 0, searchOpen: false, onSearchOpenChange: noop,
    }
    return { reads, props }
  }

  it.each([
    { available: false },
    { available: false, checkFailed: true },
    { available: true, version: '9.0.0' },
  ])('only shows the update action for a confirmed new release: %j', async (info) => {
    const { props } = setup()
    vi.mocked(api.checkUpdate).mockResolvedValue(info)
    const openSettings = vi.fn()
    render(<Sidebar {...props} onOpenSettings={openSettings} />)
    await act(async () => {})
    if (info.available) {
      await userEvent.click(screen.getByRole('button', { name: '发现新版本' }))
      expect(openSettings).toHaveBeenCalledWith('about')
    } else {
      expect(screen.queryByRole('button', { name: '发现新版本' })).toBeNull()
    }
  })

  it('coalesces remote conversation changes without rereading projects, sets, assistants or pins', async () => {
    const { reads, props } = setup()
    let changed!: (scope: 'rows' | null) => void
    vi.spyOn(api, 'onChatConversationsChanged').mockImplementation(async handler => {
      changed = handler
      return () => {}
    })
    const latest = { ...conversation('latest', 'Changed on Windows', project1), project_id: undefined, folder: undefined }
    const view = render(<Sidebar {...props} />)
    await act(async () => {})
    reads.mockResolvedValue([latest])
    act(() => { for (let i = 0; i < 10; i++) changed('rows') })
    expect(await screen.findByRole('button', { name: latest.title })).toBeInTheDocument()
    expect(reads).toHaveBeenCalledTimes(2)
    for (const read of [chatApi.getProjects, chatApi.getSets, chatApi.getAssistants, chatApi.getConversationPins]) {
      expect(read).toHaveBeenCalledTimes(1)
    }
    await act(async () => { changed('rows'); changed(null) })
    expect(chatApi.getProjects).toHaveBeenCalledTimes(2)
    expect(chatApi.getConversationPins).toHaveBeenCalledTimes(2)
    view.unmount()
  })

  it('publishes progress during a stream of row changes without retiring optimistic rows early', async () => {
    const { reads, props } = setup()
    let changed!: (scope: 'rows' | null) => void
    vi.spyOn(api, 'onChatConversationsChanged').mockImplementation(async handler => {
      changed = handler
      return () => {}
    })
    const onConversationsLoaded = vi.fn()
    render(<Sidebar {...props} onConversationsLoaded={onConversationsLoaded} />)
    await act(async () => {})
    onConversationsLoaded.mockClear()
    const row = { ...conversation('latest', 'Running on Windows', project1), project_id: undefined, folder: undefined }
    let first!: (items: ConversationListItem[]) => void
    let last!: (items: ConversationListItem[]) => void
    reads.mockImplementationOnce(() => new Promise(done => { first = done }))
      .mockImplementationOnce(() => new Promise(done => { last = done }))
    vi.useFakeTimers()
    try {
      for (let i = 0; i < 2; i++) {
        await act(async () => {
          changed('rows')
          await vi.advanceTimersByTimeAsync(100)
        })
      }
      await act(async () => first([row]))
      expect(screen.getByRole('button', { name: row.title })).toBeInTheDocument()
      expect(onConversationsLoaded).not.toHaveBeenCalled()
      await act(async () => last([{ ...row, title: 'Completed on Windows' }]))
      // Finish the sidebar's title reveal animation.
      await act(async () => { await vi.advanceTimersByTimeAsync(2_000) })
      expect(screen.getByRole('button', { name: 'Completed on Windows' })).toBeInTheDocument()
      expect(onConversationsLoaded).toHaveBeenCalledOnce()
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps Tasks navigation without Plugins or the removed Works entry', async () => {
    const { props } = setup()
    render(<Sidebar {...props} />)
    await act(async () => {})
    expect(screen.queryByRole('button', { name: '插件' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '任务' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '作品' })).not.toBeInTheDocument()
  })

  it('shows Plugins instead of Assistants in Extensions by default and updates live on custom shortcuts', async () => {
    const user = userEvent.setup()
    const { props } = setup()
    const onOpenExtensionsItem = vi.fn()
    let notifySettings: ((settings: Awaited<ReturnType<typeof getSettingsCached>>) => void) | null = null
    vi.mocked(subscribeSettings).mockImplementation((listener) => {
      notifySettings = listener
      return () => { if (notifySettings === listener) notifySettings = null }
    })

    render(<Sidebar {...props} onOpenExtensionsItem={onOpenExtensionsItem} />)
    await user.click(await screen.findByRole('button', { name: '扩展' }))

    expect(screen.getByRole('button', { name: '插件' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '知识库' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '媒体站' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '笔记' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '助手' })).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '插件' }))
    expect(onOpenExtensionsItem).toHaveBeenCalledWith('plugins')

    act(() => {
      notifySettings?.({
        chat: {},
        sidebarExtensionShortcuts: ['assistants', 'skill'],
      } as unknown as Awaited<ReturnType<typeof getSettingsCached>>)
    })
    expect(screen.getByRole('button', { name: '助手' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Skill' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '插件' })).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '助手' }))
    expect(onOpenExtensionsItem).toHaveBeenLastCalledWith('assistants')

    act(() => {
      notifySettings?.({
        chat: {},
        sidebarExtensionShortcuts: [],
      } as unknown as Awaited<ReturnType<typeof getSettingsCached>>)
    })
    expect(screen.queryByRole('button', { name: '扩展' })).not.toBeInTheDocument()
  })

  it('keeps Extensions expanded and highlights Plugins when viewing Skill or MCP under default shortcuts', async () => {
    const { props } = setup()
    render(<Sidebar {...props} extensionsActive="mcp" />)

    const pluginsButton = await screen.findByRole('button', { name: '插件' })
    expect(pluginsButton.className).toContain('font-medium')
    expect(screen.getByRole('button', { name: '扩展' })).toHaveAttribute('aria-expanded', 'true')
  })

  it('honors disabled auto checks while accepting update notifications and disposing the listener', async () => {
    const { props } = setup()
    vi.mocked(getSettingsCached).mockResolvedValue({ chat: {}, autoCheckUpdate: false } as Awaited<ReturnType<typeof getSettingsCached>>)
    let notify: (info: UpdateInfo) => void = () => {}
    const dispose = vi.fn()
    vi.mocked(api.onUpdateAvailable).mockImplementation(async (listener) => { notify = listener; return dispose })
    const view = render(<Sidebar {...props} />)
    await act(async () => {})
    expect(api.checkUpdate).not.toHaveBeenCalled()
    expect(screen.queryByRole('button', { name: '发现新版本' })).toBeNull()
    act(() => notify({ available: true, version: '9.0.0' }))
    expect(screen.getByRole('button', { name: '发现新版本' })).toBeTruthy()
    act(() => notify({ available: false }))
    expect(screen.queryByRole('button', { name: '发现新版本' })).toBeNull()
    view.unmount()
    expect(dispose).toHaveBeenCalledOnce()
  })

  it('does not reload the catalog when navigation callbacks or the selected group change', async () => {
    const { reads, props } = setup()
    const view = render(<Sidebar {...props} />)
    await act(async () => {})
    view.rerender(<Sidebar {...props} selectedProject={project1} onSelectProject={() => {}} onSelectSet={() => {}} />)
    await act(async () => {})
    expect(reads).toHaveBeenCalledTimes(1)
    view.rerender(<Sidebar {...props} refreshKey={1} />)
    await act(async () => {})
    expect(reads).toHaveBeenCalledTimes(2)
  })

  it('finishes initial loading after a StrictMode effect restart', async () => {
    const { reads, props } = setup()
    const latest = { ...conversation('latest', 'Latest conversation', project1), project_id: undefined, folder: undefined }
    reads.mockResolvedValue([latest])
    render(<StrictMode><Sidebar {...props} /></StrictMode>)
    expect(await screen.findByRole('button', { name: latest.title })).toBeInTheDocument()
    expect(screen.queryByLabelText('加载中')).not.toBeInTheDocument()
  })

  it('reports failed history reads, recovers on refresh, and keeps previously loaded chats', async () => {
    const { reads, props } = setup()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    reads.mockRejectedValueOnce(new Error('read conversations dir: access denied'))
    const view = render(<><Sidebar {...props} /><AppNoticeHost lang="zh" /></>)
    expect(await screen.findByRole('alert')).toHaveTextContent('侧栏加载失败')
    expect(screen.getByRole('alert')).toHaveTextContent('access denied')

    const latest = { ...conversation('recovered', 'Recovered history', project1), project_id: undefined, folder: undefined }
    reads.mockResolvedValue([latest])
    view.rerender(<><Sidebar {...props} refreshKey={1} /><AppNoticeHost lang="zh" /></>)
    expect(await screen.findByRole('button', { name: latest.title })).toBeInTheDocument()

    reads.mockRejectedValueOnce('read conversations dir: temporarily unavailable')
    view.rerender(<><Sidebar {...props} refreshKey={2} /><AppNoticeHost lang="zh" /></>)
    expect(await screen.findByText(/temporarily unavailable/, { selector: '[role="alert"]' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: latest.title })).toBeInTheDocument()
  })

  it('coalesces refreshes during a slow read and publishes the final catalog', async () => {
    const { reads, props } = setup()
    let resolve!: (items: ConversationListItem[]) => void
    reads.mockImplementationOnce(() => new Promise(done => { resolve = done }))
    const latest = { ...conversation('latest', 'Latest conversation', project1), project_id: undefined, folder: undefined }
    reads.mockResolvedValue([latest])
    const onConversationsLoaded = vi.fn()
    props.onConversationsLoaded = onConversationsLoaded
    const view = render(<Sidebar {...props} />)
    for (let refreshKey = 1; refreshKey <= 10; refreshKey++) {
      view.rerender(<Sidebar {...props} refreshKey={refreshKey} />)
    }
    expect(reads).toHaveBeenCalledTimes(1)
    await act(async () => { resolve([]) })
    expect(reads).toHaveBeenCalledTimes(2)
    expect(await screen.findByRole('button', { name: latest.title })).toBeInTheDocument()
    // Only the fresh result may retire optimistic rows created during the read.
    expect(onConversationsLoaded).toHaveBeenCalledTimes(1)
  })

  it('does not navigate from a response after the sidebar has unmounted', async () => {
    const { props } = setup()
    let resolve!: (items: ChatProject[]) => void
    vi.mocked(chatApi.getProjects).mockImplementationOnce(() => new Promise(done => { resolve = done }))
    const onSelectProject = vi.fn()
    const view = render(<Sidebar {...props} selectedProject={project1} onSelectProject={onSelectProject} />)
    await act(async () => {})
    view.unmount()
    await act(async () => { resolve([]) })
    expect(onSelectProject).not.toHaveBeenCalled()
  })

  it('waits for the remaining reads after one fails, then recovers on a queued refresh', async () => {
    const { reads, props } = setup()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    vi.mocked(chatApi.getProjects).mockRejectedValueOnce(new Error('temporary failure'))
    let finish!: () => void
    vi.mocked(chatApi.getSets).mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve([]) }))
    const view = render(<Sidebar {...props} />)
    await act(async () => {})
    view.rerender(<Sidebar {...props} refreshKey={1} />)
    await act(async () => {})
    expect(reads).toHaveBeenCalledTimes(1)
    const latest = { ...conversation('recovered', 'Recovered conversation', project1), project_id: undefined, folder: undefined }
    reads.mockResolvedValue([latest])
    await act(async () => finish())
    expect(reads).toHaveBeenCalledTimes(2)
    expect(await screen.findByRole('button', { name: latest.title })).toBeInTheDocument()
  })
})


describe('Sidebar view choice', () => {
  const preferenceKeys = ['kivio-chat-sidebar-view', 'kivio-chat-recent-hides-projects', 'kivio-chat-recent-hides-sets']
  beforeEach(() => preferenceKeys.forEach(key => window.localStorage.removeItem(key)))
  afterEach(() => preferenceKeys.forEach(key => window.localStorage.removeItem(key)))

  function setup() {
    const set = { id: 'writing', name: '写作', created_at: 1, updated_at: 1 }
    const projectChat = conversation('project-chat', '修改导航', project1)
    const setChat = { ...conversation('set-chat', '润色文章', project2), project_id: undefined, folder: undefined, set_id: set.id }
    const looseChat = { ...conversation('loose-chat', '随便聊聊', project2), project_id: undefined, folder: undefined }
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([project1, project2])
    vi.spyOn(chatApi, 'getSets').mockResolvedValue([set])
    vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
    vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
    vi.spyOn(chatApi, 'getConversations').mockResolvedValue([projectChat, setChat, looseChat])
    const props: SidebarProps = {
      lang: 'zh', selectedProject: project2, selectedSet: null,
      onSelectProject: vi.fn(), onSelectSet: vi.fn(), onSelectConversation: vi.fn(),
      onNewConversation: vi.fn(), onOpenSettings: vi.fn(), onOpenExtensionsItem: vi.fn(),
      onSelectLang: vi.fn(), onOpenUsage: vi.fn(), collapsed: false, onToggleCollapsed: vi.fn(),
      refreshKey: 0, searchOpen: false, onSearchOpenChange: vi.fn(),
    }
    return { props, projectChat, setChat, looseChat, set }
  }

  it('keeps manually positioned rows while switching from the device summary to editable groups', async () => {
    const { props, projectChat } = setup()
    const hosts = ['Local', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    const runtime = { ...getSharedEnvironmentRegistry().getSnapshot(), defaultEnvironmentId: 'Local', entries: hosts }
    const latest = { ...projectChat, id: 'newer', title: '新消息', updated_at: 10 }
    const pins = { [project1.id]: [{ id: latest.id, row: 1 }] }
    const catalog = [{
      environmentId: 'Local', label: 'Local', ready: true, online: true,
      loading: false, partial: false, tasks: [], pending: [], conversationPins: pins,
      snapshot: normalizeShellSnapshot({
        projects: [{ id: project1.id, name: project1.name }],
        threads: [latest, projectChat].map((c, i) => ({ id: c.id, projectId: project1.id, title: c.title, updatedAt: 10 - i })),
      }),
    }]
    vi.spyOn(sidebarDevices, 'useSidebarDevices').mockReturnValue({ runtime, owner: 'Local', hosts, catalog, devices: [], refresh: vi.fn() })
    let finish!: () => void
    vi.mocked(chatApi.getConversationPins).mockResolvedValue(pins)
    vi.mocked(chatApi.getConversations).mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve([latest, projectChat])
    }))
    render(<Sidebar {...props} onNavigateDevice={vi.fn()} />)
    await userEvent.click(await screen.findByRole('button', { name: '项目', current: false }))
    const checkOrder = () => expect(screen.getAllByText(/^(修改导航|新消息)$/).map(e => e.textContent)).toEqual(['修改导航', '新消息'])
    checkOrder()
    await act(async () => finish())
    checkOrder()
  })

  it.each(['classic', 'flat'])('only shows device icons on two-line cards during %s host handoff', async sidebarView => {
    window.localStorage.setItem('kivio-chat-sidebar-view', sidebarView)
    const { props, looseChat } = setup()
    const navigate = vi.fn()
    const hosts = ['Local', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    const runtime = { ...getSharedEnvironmentRegistry().getSnapshot(), entries: hosts }
    const agent_runtime = { kind: 'external' as const, externalAgentId: 'codex' }
    const catalog = hosts.map(({ target }) => ({
      environmentId: target.environmentId, label: target.label, ready: true, online: true,
      loading: false, partial: false, tasks: [], pending: [],
      snapshot: normalizeShellSnapshot({ threads: [{
        id: looseChat.id, title: target.label + ' chat', updatedAt: 4, extra: { agent_runtime },
      }] }),
    }))
    vi.spyOn(sidebarDevices, 'useSidebarDevices').mockReturnValue({
      runtime, owner: 'Local', hosts, catalog, devices: catalog.slice(1), refresh: vi.fn(),
    })
    let finish!: () => void
    vi.mocked(chatApi.getConversations).mockImplementationOnce(() => new Promise(resolve => {
      finish = () => resolve([{ ...looseChat, agent_runtime, title: 'Local chat' }])
    }))
    const { container } = render(<Sidebar {...props} onNavigateDevice={navigate} />)
    const checkIcons = () => {
      expect(screen.getAllByText('Local chat')).toHaveLength(1)
      expect(screen.getAllByText('Studio chat')).toHaveLength(1)
      expect(container.querySelectorAll('img[src="/agent-icons/codex.svg"]')).toHaveLength(2)
      for (const name of ['Local', 'Studio']) {
        expect(screen.queryAllByRole('img', { name })).toHaveLength(sidebarView === 'flat' ? 1 : 0)
      }
    }
    await act(async () => {})
    checkIcons()
    const background = screen.getByText('Studio chat')
    if (sidebarView === 'classic') expect(background.closest('button')).toHaveAttribute('title', 'Studio')
    expect(screen.queryByRole('button', { name: '归档' })).toBeNull()
    await act(async () => finish())
    checkIcons()
    expect(screen.getByText('Studio chat')).toBe(background)
    await userEvent.click(background)
    expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'Studio', id: looseChat.id })
    expect(props.onSelectConversation).not.toHaveBeenCalled()
  })

  it.each([0, 1])('routes duplicate IDs to their owner and keeps Studio at device index %i', async index => {
    const user = userEvent.setup()
    const { props, projectChat } = setup()
    const navigate = vi.fn()
    const hosts = ['Local', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    if (index === 0) hosts.reverse()
    const runtime = { ...getSharedEnvironmentRegistry().getSnapshot(), defaultEnvironmentId: 'Local', entries: hosts }
    const devices = [{
      environmentId: 'Studio', label: 'Studio', ready: true, online: true,
      loading: false, partial: false, tasks: [], pending: [],
      snapshot: normalizeShellSnapshot({
        projects: [{ id: project1.id, name: project1.name }],
        threads: [{ id: projectChat.id, projectId: project1.id, title: '远端对话', updatedAt: 1 }],
      }),
    }]
    vi.spyOn(sidebarDevices, 'useSidebarDevices').mockReturnValue({ runtime, owner: 'Local', hosts, catalog: devices, devices, refresh: vi.fn() })
    render(<Sidebar {...props} onNavigateDevice={navigate} />)
    expect(screen.queryByLabelText('侧栏设备范围')).toBeNull()
    await user.click(await screen.findByRole('button', { name: '项目', current: false }))
    await screen.findByText(projectChat.title)
    expect(screen.getAllByText(project1.name)).toHaveLength(2)
    const studio = screen.getByRole('button', { name: /项目1 · Studio/ })
    expect(studio).toContainElement(screen.getAllByText(project1.name)[index])
    expect(within(studio.closest('.kv-sidebar-group-row')!).getByRole('img', { name: 'Studio' })).toBeVisible()
    expect(within(screen.getByText('远端对话').closest('button')!).queryByRole('img', { name: 'Studio' })).toBeNull()
    await user.click(studio)
    expect(navigate).toHaveBeenCalledWith(expect.objectContaining({ environmentId: 'Studio', kind: 'project', id: project1.id }))
    await user.click(screen.getByText('远端对话'))
    expect(navigate).toHaveBeenCalledWith({ environmentId: 'Studio', kind: 'conversation', id: projectChat.id })
    expect(props.onSelectProject).not.toHaveBeenCalled()
    expect(props.onSelectConversation).not.toHaveBeenCalled()
    await user.click(screen.getByText(projectChat.title))
    expect(props.onSelectConversation).toHaveBeenCalledOnce()
    expect(navigate).toHaveBeenCalledTimes(2)
    await user.click(screen.getByRole('button', { name: '最近' }))
    await toggleView(user, '切换为扁平视图')
    await user.click(screen.getByRole('button', { name: '筛选对话归属' }))
    await user.click(await screen.findByTitle('项目1 · Studio'))
    expect(navigate).toHaveBeenLastCalledWith({ kind: 'project', id: project1.id, environmentId: 'Studio' })
    expect(props.onSelectProject).not.toHaveBeenCalled()
  })

  async function toggleView(user: ReturnType<typeof userEvent.setup>, name: string) {
    await user.click(await screen.findByRole('button', { name: '对话列表操作' }))
    await user.click(await screen.findByRole('menuitem', { name }))
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
  }

  it.each(['最近', '集', '项目'])('restores the last selected %s tab after reopening', async label => {
    const user = userEvent.setup()
    const { props } = setup()
    const view = render(<Sidebar {...props} />)
    await user.click(await screen.findByRole('button', { name: '项目', current: false }))
    await user.click(screen.getByRole('button', { name: label }))
    view.unmount()
    render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: label, current: true })).toBeInTheDocument()
    expect(props.onSelectConversation).not.toHaveBeenCalled()
    expect(props.onSelectProject).not.toHaveBeenCalled()
    expect(props.onSelectSet).not.toHaveBeenCalled()
  })

  it.each([null, 'removed-tab'])('defaults to Recent for an absent or invalid saved tab (%s)', async value => {
    if (value !== null) window.localStorage.setItem('kivio-chat-sidebar-tab', value)
    const { props } = setup()
    render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: '最近', current: true })).toBeInTheDocument()
  })

  it('keeps tab switching usable when local storage is unavailable', async () => {
    const { props } = setup()
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('unavailable') })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('unavailable') })
    const user = userEvent.setup()
    render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: '最近', current: true })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '项目', current: false }))
    expect(screen.getByRole('button', { name: '项目', current: true })).toBeInTheDocument()
  })

  it.each(['classic', 'flat'])('omits new chat and search from the %s list menu', async sidebarView => {
    window.localStorage.setItem('kivio-chat-sidebar-view', sidebarView)
    const user = userEvent.setup()
    const { props } = setup()
    render(<Sidebar {...props} />)
    await user.click(await screen.findByRole('button', { name: '对话列表操作' }))
    expect(screen.queryByRole('menuitem', { name: '新建聊天' })).not.toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: '搜索对话' })).not.toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: sidebarView === 'flat' ? '切换为经典视图' : '切换为扁平视图' })).toBeInTheDocument()
  })

  it.each(['set_id', 'setId'] as const)('hides set chats from Recent using %s, remembers the choice, and can restore them', async setIdKey => {
    const user = userEvent.setup()
    const { props, projectChat, setChat, looseChat, set } = setup()
    vi.mocked(chatApi.getConversations).mockResolvedValue([
      projectChat, { ...setChat, set_id: undefined, [setIdKey]: set.id }, looseChat,
    ])
    const view = render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: setChat.title })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    const option = await screen.findByRole('menuitemcheckbox', { name: '最近中隐藏集内对话' })
    expect(option).toHaveAttribute('aria-checked', 'false')
    await user.click(option)
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
    expect(screen.queryByRole('button', { name: setChat.title })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: projectChat.title })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: looseChat.title })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '集', current: false }))
    expect(await screen.findByRole('button', { name: setChat.title })).toBeInTheDocument()
    view.unmount()
    render(<Sidebar {...props} />)
    await user.click(await screen.findByRole('button', { name: '最近', current: false }))
    expect(await screen.findByRole('button', { name: looseChat.title })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: setChat.title })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    expect(screen.getByRole('menuitemcheckbox', { name: '最近中隐藏集内对话' })).toHaveAttribute('aria-checked', 'true')
    await user.click(screen.getByRole('menuitemcheckbox', { name: '最近中隐藏项目对话' }))
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
    expect(screen.queryByRole('button', { name: projectChat.title })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: setChat.title })).not.toBeInTheDocument()

    await toggleView(user, '切换为扁平视图')
    expect(screen.getByRole('button', { name: setChat.title })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: projectChat.title })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    expect(screen.queryByRole('menuitemcheckbox')).not.toBeInTheDocument()
    await user.click(screen.getByRole('menuitem', { name: '切换为经典视图' }))
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    await user.click(screen.getByRole('menuitemcheckbox', { name: '最近中隐藏集内对话' }))
    expect(await screen.findByRole('button', { name: setChat.title })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: projectChat.title })).not.toBeInTheDocument()
    expect(window.localStorage.getItem('kivio-chat-recent-hides-sets')).toBe('0')
  })

  it('keeps both views available and remembers the choice across remounts', async () => {
    const user = userEvent.setup()
    const { props, projectChat } = setup()
    const view = render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: '最近', current: true })).toBeInTheDocument()
    await toggleView(user, '切换为扁平视图')
    expect(screen.queryByRole('button', { name: '最近' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '筛选对话归属' })).toHaveTextContent('全部对话')
    expect(screen.queryByRole('button', { name: '搜索对话' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: projectChat.title })).toHaveTextContent(project1.name)
    expect(props.onSelectConversation).not.toHaveBeenCalled()
    view.unmount()
    const restored = render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: '筛选对话归属' })).toBeInTheDocument()
    await toggleView(user, '切换为经典视图')
    await user.click(screen.getByRole('button', { name: '项目', current: false }))
    expect(await screen.findByRole('button', { name: projectChat.title })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '集', current: false }))
    expect(await screen.findByText('写作')).toBeInTheDocument()
    restored.unmount()
    render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: '集', current: true })).toBeInTheDocument()
  })

  it('hides project chats from Recent when asked, keeps them under Projects, and remembers it', async () => {
    window.localStorage.removeItem('kivio-chat-recent-hides-projects')
    const user = userEvent.setup()
    const { props, projectChat, setChat, looseChat } = setup()
    const view = render(<Sidebar {...props} />)
    expect(await screen.findByRole('button', { name: projectChat.title })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    const option = await screen.findByRole('menuitemcheckbox', { name: '最近中隐藏项目对话' })
    expect(option).toHaveAttribute('aria-checked', 'false')
    await user.click(option)

    await waitFor(() => expect(screen.queryByRole('button', { name: projectChat.title })).not.toBeInTheDocument())
    expect(screen.getByRole('button', { name: setChat.title })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: looseChat.title })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '项目', current: false }))
    expect(await screen.findByRole('button', { name: projectChat.title })).toBeInTheDocument()

    view.unmount()
    render(<Sidebar {...props} />)
    await user.click(await screen.findByRole('button', { name: '最近', current: false }))
    expect(await screen.findByRole('button', { name: looseChat.title })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: projectChat.title })).not.toBeInTheDocument()
    window.localStorage.removeItem('kivio-chat-recent-hides-projects')
  })

  it('opens the selected project or set and creates in that group', async () => {
    const user = userEvent.setup()
    const { props, projectChat, setChat, looseChat, set } = setup()
    render(<Sidebar {...props} />)
    await toggleView(user, '切换为扁平视图')
    for (const [label, visible, hidden] of [
      ['项目 · 项目1', projectChat, setChat],
      ['集 · 写作', setChat, looseChat],
      ['未分组', looseChat, projectChat],
    ] as const) {
      await user.click(screen.getByRole('button', { name: '筛选对话归属' }))
      await user.click(screen.getByRole('option', { name: label }))
      expect(screen.getByRole('button', { name: '筛选对话归属' })).toHaveTextContent(label.split(' · ').pop()!)
      expect(screen.getByRole('button', { name: visible.title })).toBeInTheDocument()
      expect(screen.queryByRole('button', { name: hidden.title })).not.toBeInTheDocument()
    }
    expect(props.onSelectProject).toHaveBeenCalledWith(project1)
    expect(props.onSelectSet).toHaveBeenCalledWith(set)
    expect(props.onSelectConversation).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: looseChat.title }))
    expect(props.onSelectConversation).toHaveBeenCalledWith(looseChat.id, looseChat, { project: null, set: null })
    await user.click(screen.getByRole('button', { name: '筛选对话归属' }))
    await user.click(screen.getByRole('option', { name: '集 · 写作' }))
    await user.click(screen.getByRole('button', { name: '在当前归属中新建聊天' }))
    expect(props.onSelectSet).toHaveBeenCalledWith(set)
    expect(props.onNewConversation).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: '筛选对话归属' }))
    await user.click(screen.getByRole('option', { name: '项目 · 项目2' }))
    expect(screen.getByRole('status')).toHaveTextContent('当前列表中没有此归属的对话')
    await user.click(screen.getByRole('button', { name: '在当前归属中新建聊天' }))
    expect(props.onSelectProject).toHaveBeenCalledWith(project2)
  })

  it('clears only the filtered list after confirmation, even with another project open', async () => {
    const user = userEvent.setup()
    const { props, setChat } = setup()
    const confirm = vi.spyOn(dialogs, 'confirmDialog').mockResolvedValue(false)
    const remove = vi.spyOn(chatApi, 'deleteConversation').mockResolvedValue([])
    render(<Sidebar {...props} />)
    await toggleView(user, '切换为扁平视图')
    await user.click(screen.getByRole('button', { name: '筛选对话归属' }))
    await user.click(screen.getByRole('option', { name: '集 · 写作' }))
    for (const accepted of [false, true]) {
      confirm.mockResolvedValue(accepted)
      await user.click(screen.getByRole('button', { name: '对话列表操作' }))
      await user.click(screen.getByRole('menuitem', { name: '清空当前列表' }))
      await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())
      if (!accepted) expect(remove).not.toHaveBeenCalled()
    }
    expect(confirm).toHaveBeenLastCalledWith(expect.objectContaining({
      message: '确定删除当前列表中的 1 条对话？此操作无法撤销。',
    }))
    expect(remove).toHaveBeenCalledTimes(1)
    expect(remove).toHaveBeenCalledWith(setChat.id)
  })

  it('adds a project in flat view, reports save failure, and creates the next chat in the new project', async () => {
    const user = userEvent.setup()
    const { props } = setup()
    const created = { ...project1, id: 'new-project', name: '新工程', root_path: '/tmp/new-project' }
    vi.mocked(nativeDialog.open).mockResolvedValue('/tmp/new-project')
    const create = vi.spyOn(chatApi, 'createProject').mockRejectedValueOnce(new Error('保存失败'))
      .mockImplementationOnce(async () => {
        vi.mocked(chatApi.getProjects).mockResolvedValue([created, project1, project2])
        return created
      })
    render(<Sidebar {...props} />)
    await toggleView(user, '切换为扁平视图')
    await user.click(screen.getByRole('button', { name: '新建项目' }))
    await user.click(screen.getByRole('option', { name: /打开本地文件夹/ }))
    expect(await screen.findByText('/tmp/new-project')).toBeInTheDocument()
    const nameInput = screen.getByLabelText('项目名称')
    expect(nameInput).toHaveValue('new-project')
    await user.clear(nameInput)
    await user.type(nameInput, created.name)
    await user.click(screen.getByRole('button', { name: '创建项目' }))
    expect(await screen.findByText('保存失败')).toBeInTheDocument()
    expect(props.onSelectProject).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: '创建项目' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(create).toHaveBeenCalledTimes(2)
    expect(create).toHaveBeenLastCalledWith(created.name, null, null, '/tmp/new-project')
    expect(props.onSelectProject).toHaveBeenCalledWith(created)
    expect(screen.getByRole('button', { name: '筛选对话归属' })).toHaveAttribute('title', '项目 · 新工程')
    vi.mocked(props.onSelectProject).mockClear()
    await user.click(screen.getByRole('button', { name: '在当前归属中新建聊天' }))
    expect(props.onSelectProject).toHaveBeenCalledWith(created)
    expect(props.onNewConversation).not.toHaveBeenCalled()
  })

  it('debounces scroll idle with an isolated owner token and releases scrolling on unmount', async () => {
    resetScrollIdleForTest()
    const { props } = setup()
    const view = render(<Sidebar {...props} />)
    await screen.findByRole('button', { name: '修改导航' })

    const scroller = view.container.querySelector('.kv-sidebar-groups') as HTMLElement
    expect(scroller).toBeTruthy()

    vi.useFakeTimers()
    try {
      const otherOwner = {}
      setListScrolling(true, otherOwner)

      fireEvent.scroll(scroller)
      expect(isListScrolling()).toBe(true)

      // Advance partway, fire another scroll: prior timer must be cleared so 100ms later it is still scrolling.
      vi.advanceTimersByTime(100)
      fireEvent.scroll(scroller)
      vi.advanceTimersByTime(100)
      // Release external owner; sidebar's refreshed timer (60ms left) should still keep scrolling active.
      setListScrolling(false, otherOwner)
      expect(isListScrolling()).toBe(true)

      // After the refreshed timer expires, scrolling stops.
      vi.advanceTimersByTime(65)
      expect(isListScrolling()).toBe(false)

      // Another scroller active concurrently must NOT be cleared when sidebar's timer fires.
      setListScrolling(true, otherOwner)
      fireEvent.scroll(scroller)
      vi.advanceTimersByTime(200)
      expect(isListScrolling()).toBe(true)
      setListScrolling(false, otherOwner)
      expect(isListScrolling()).toBe(false)

      // Unmounting mid-scroll releases the sidebar owner immediately.
      fireEvent.scroll(scroller)
      expect(isListScrolling()).toBe(true)
      view.unmount()
      expect(isListScrolling()).toBe(false)
    } finally {
      vi.useRealTimers()
      resetScrollIdleForTest()
    }
  })

  it('surfaces errors via notifyError on move/delete-set failures and reloads in finally on partial clear failure', async () => {
    const user = userEvent.setup()
    const { props, projectChat, setChat, set } = setup()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    vi.spyOn(dialogs, 'confirmDialog').mockResolvedValue(true)

    const updateSpy = vi.spyOn(chatApi, 'updateConversation')
      .mockRejectedValueOnce(new Error('移动项目失败'))
      .mockRejectedValueOnce(new Error('移动到集失败'))
    const deleteSetSpy = vi.spyOn(chatApi, 'deleteSet').mockRejectedValueOnce(new Error('删除集失败'))
    const deleteConvSpy = vi.spyOn(chatApi, 'deleteConversation')
      .mockResolvedValueOnce([])
      .mockRejectedValueOnce(new Error('磁盘忙碌'))
      .mockResolvedValueOnce([])

    const view = render(<Sidebar {...props} selectedProject={null} />)
    await screen.findByRole('button', { name: projectChat.title })

    // 1. Move conversation to project failure surfaces notifyError.
    const row = screen.getByRole('button', { name: projectChat.title }).closest('.kv-conv-row') as Element
    await user.pointer({ keys: '[MouseRight>]', target: row })
    await user.click(await screen.findByRole('menuitem', { name: '添加到项目' }))
    const projectSubmenu = await screen.findByRole('menu', { name: '添加到项目' })
    await user.click(within(projectSubmenu).getByRole('button', { name: project2.name }))
    await waitFor(() => {
      expect(getNotices()).toContainEqual(expect.objectContaining({ tone: 'error', message: '移动项目失败' }))
    })
    expect(updateSpy).toHaveBeenCalledWith(projectChat.id, { projectId: project2.id })
    act(() => getNotices().forEach(n => dismissNotice(n.id)))
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())

    // 2. Move conversation to set failure surfaces notifyError.
    await user.pointer({ keys: '[MouseRight>]', target: row })
    await user.click(await screen.findByRole('menuitem', { name: '移动到集' }))
    const setSubmenu = await screen.findByRole('menu', { name: '移动到集' })
    await user.click(within(setSubmenu).getByRole('button', { name: set.name }))
    await waitFor(() => {
      expect(getNotices()).toContainEqual(expect.objectContaining({ tone: 'error', message: '移动到集失败' }))
    })
    expect(updateSpy).toHaveBeenCalledWith(projectChat.id, { setId: set.id })
    act(() => getNotices().forEach(n => dismissNotice(n.id)))
    await waitFor(() => expect(screen.queryByRole('menu')).not.toBeInTheDocument())

    // 3. Delete set failure surfaces notifyError.
    await user.click(screen.getByRole('button', { name: '集', current: false }))
    const setGroup = screen.getByText(set.name).closest('.kv-sidebar-group') as HTMLElement
    await user.click(within(setGroup).getByRole('button', { name: '集操作' }))
    await user.click(await screen.findByRole('menuitem', { name: '删除集' }))
    await waitFor(() => {
      expect(getNotices()).toContainEqual(expect.objectContaining({ tone: 'error', message: '删除集失败' }))
    })
    expect(deleteSetSpy).toHaveBeenCalledWith(set.id)
    act(() => getNotices().forEach(n => dismissNotice(n.id)))

    // 4. Clear all conversations with partial failure settles all deletions, notifies error, and still reloads sidebar.
    await user.click(screen.getByRole('button', { name: '最近', current: false }))
    const reloadCountBefore = vi.mocked(chatApi.getConversations).mock.calls.length
    await user.click(screen.getByRole('button', { name: '对话列表操作' }))
    await user.click(await screen.findByRole('menuitem', { name: /清空|删除全部/ }))
    await waitFor(() => {
      expect(deleteConvSpy).toHaveBeenCalledTimes(3)
      expect(vi.mocked(chatApi.getConversations).mock.calls.length).toBeGreaterThan(reloadCountBefore)
      expect(getNotices()).toContainEqual(expect.objectContaining({ tone: 'error', message: expect.stringContaining('磁盘忙碌') }))
    })
    expect(setChat.id).toBeTruthy()
    view.unmount()
  })

  it('keeps the scroll container, list DOM, scrollTop, row order, and active selection stable across A -> B -> A device switches', async () => {
    const user = userEvent.setup()
    const { props } = setup()
    const localSession = {}
    const studioSession = {}
    const hosts = ['Local', 'Studio'].map(label => ({
      target: { kind: 'KivioLink' as const, environmentId: label, label }, enabled: true, profile: null,
    }))
    const runtime = { ...getSharedEnvironmentRegistry().getSnapshot(), defaultEnvironmentId: 'Local', entries: hosts }
    const localConv: ConversationListItem = {
      ...conversation('conv-a', '本地对齐对话', project1),
      project_id: undefined,
      folder: undefined,
      updated_at: 100,
      environmentId: 'Local',
    }
    const studioConv: ConversationListItem = {
      ...conversation('conv-b', '远端对齐对话', project1),
      project_id: undefined,
      folder: undefined,
      updated_at: 100,
      environmentId: 'Studio',
    }
    const localHost = {
      environmentId: 'Local', label: 'Local', ready: true, online: true,
      loading: false, partial: false, tasks: [], pending: [],
      snapshot: normalizeShellSnapshot({
        projects: [{ id: project1.id, name: project1.name }],
        threads: [{ id: localConv.id, title: localConv.title, updatedAt: 100 }],
      }),
    }
    const studioHost = {
      environmentId: 'Studio', label: 'Studio', ready: true, online: true,
      loading: false, partial: false, tasks: [], pending: [],
      snapshot: normalizeShellSnapshot({
        projects: [{ id: 'studio-proj', name: '远端项目' }],
        threads: [{ id: studioConv.id, title: studioConv.title, updatedAt: 100 }],
      }),
    }
    const catalog = [localHost, studioHost]
    let activeOwner = 'Local'
    vi.spyOn(sidebarDevices, 'useSidebarDevices').mockImplementation(() => ({
      runtime,
      owner: activeOwner,
      hosts,
      catalog,
      devices: catalog.filter(host => host.environmentId !== activeOwner),
      refresh: vi.fn(),
    }))

    let resolveStudioRows!: (value: { conversations: ConversationListItem[]; delegatedParents: Record<string, ConversationListItem> }) => void
    let studioReadCount = 0
    vi.spyOn(chatApiModule, 'chatApiFor').mockImplementation((targetView) => {
      const envId = targetView?.environmentId ?? 'Local'
      const base = {
        ...chatApi,
        getAssistants: vi.fn().mockResolvedValue([]),
        getSets: vi.fn().mockResolvedValue([]),
        getConversationPins: vi.fn().mockResolvedValue({}),
      }
      if (envId === 'Studio') {
        return {
          ...base,
          getProjects: vi.fn().mockResolvedValue([{ id: 'studio-proj', name: '远端项目', created_at: 1, updated_at: 1, environmentId: 'Studio' }]),
          getSidebarConversations: vi.fn().mockImplementation(() => {
            studioReadCount += 1
            if (studioReadCount === 1) {
              return new Promise((resolve) => { resolveStudioRows = resolve })
            }
            return Promise.resolve({ conversations: [studioConv], delegatedParents: {} })
          }),
        } as unknown as ReturnType<typeof chatApiModule.chatApiFor>
      }
      return {
        ...base,
        getProjects: vi.fn().mockResolvedValue([{ ...project1, environmentId: 'Local' }]),
        getSidebarConversations: vi.fn().mockResolvedValue({ conversations: [localConv], delegatedParents: {} }),
      } as unknown as ReturnType<typeof chatApiModule.chatApiFor>
    })

    const onSelectProject = vi.fn()
    const navigate = vi.fn()
    selectEnvironmentView('Local', true, localSession)
    window.history.replaceState(null, '', '/?env=Local#chat/conv-a')

    try {
      const rendered = render(
        <Sidebar
          {...props}
          ownerEnvironmentId="Local"
          currentConversationId="conv-a"
          selectedProject={{ ...project1, environmentId: 'Local' }}
          onSelectProject={onSelectProject}
          onNavigateDevice={navigate}
        />,
      )
      await screen.findByRole('button', { name: localConv.title })
      const scroller = rendered.container.querySelector('.kv-sidebar-groups') as HTMLElement
      const listRoot = rendered.container.querySelector('.mt-1\\.5 > div') as HTMLElement
      expect(scroller).toBeTruthy()
      expect(listRoot).toBeTruthy()

      // Simulate a scrolled sidebar list and record user scrollTop.
      let mockScrollTop = 240
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 1200 })
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 300 })
      Object.defineProperty(scroller, 'scrollTop', {
        configurable: true,
        get: () => mockScrollTop,
        set: (value: number) => { mockScrollTop = value },
      })
      fireEvent.scroll(scroller)

      const orderBefore = screen.getAllByRole('button', { name: /对齐对话/ }).map(el => el.textContent)
      expect(orderBefore).toHaveLength(2)

      // 1. Click Studio conversation while scrolled: routes to Studio.
      await user.click(screen.getByRole('button', { name: studioConv.title }))
      expect(navigate).toHaveBeenCalledWith({ kind: 'conversation', environmentId: 'Studio', id: studioConv.id })

      // 2. Switch environment A -> B (first visit, Studio rows still pending).
      // Simulate browser attempting to clamp scrollTop to 0 during switch; layout restoration must preserve 240.
      act(() => {
        mockScrollTop = 0
        activeOwner = 'Studio'
        window.history.replaceState(null, '', '/?env=Studio#chat/conv-b')
        selectEnvironmentView('Studio', false, studioSession)
      })
      rendered.rerender(
        <Sidebar
          {...props}
          ownerEnvironmentId="Studio"
          transitionConversationId="conv-b"
          currentConversationId={undefined}
          selectedProject={null}
          onSelectProject={onSelectProject}
          onNavigateDevice={navigate}
        />,
      )

      // Scroll container and ConversationList root must stay mounted (never recreated!) and scrollTop restored.
      expect(rendered.container.querySelector('.kv-sidebar-groups')).toBe(scroller)
      expect(rendered.container.querySelector('.mt-1\\.5 > div')).toBe(listRoot)
      expect(scroller.scrollTop).toBe(240)
      // Studio row is immediately highlighted even before getSidebarConversations resolves.
      const pendingStudioBtn = screen.getByRole('button', { name: studioConv.title })
      expect(pendingStudioBtn).toHaveClass('is-active')
      expect(pendingStudioBtn).toHaveAttribute('aria-current', 'page')
      // Deterministic order with equal updated_at does not shuffle across devices.
      expect(screen.getAllByRole('button', { name: /对齐对话/ }).map(el => el.textContent)).toEqual(orderBefore)

      // 3. Finish Studio hydration: scrollTop, DOM container, order, and selection stay intact; stale Local project never clears route.
      await act(async () => {
        resolveStudioRows({ conversations: [studioConv], delegatedParents: {} })
      })
      expect(rendered.container.querySelector('.kv-sidebar-groups')).toBe(scroller)
      expect(rendered.container.querySelector('.mt-1\\.5 > div')).toBe(listRoot)
      expect(scroller.scrollTop).toBe(240)
      expect(screen.getByRole('button', { name: studioConv.title }).closest('.kv-conv-row')).toHaveClass('is-active')
      expect(screen.getAllByRole('button', { name: /对齐对话/ }).map(el => el.textContent)).toEqual(orderBefore)
      expect(onSelectProject).not.toHaveBeenCalled()

      // 4. Switch back B -> A: scroll container, list DOM, and scrollTop remain intact.
      await user.click(screen.getByRole('button', { name: localConv.title }))
      expect(navigate).toHaveBeenLastCalledWith({ kind: 'conversation', environmentId: 'Local', id: localConv.id })
      act(() => {
        activeOwner = 'Local'
        window.history.replaceState(null, '', '/?env=Local#chat/conv-a')
        selectEnvironmentView('Local', true, localSession)
      })
      rendered.rerender(
        <Sidebar
          {...props}
          ownerEnvironmentId="Local"
          transitionConversationId="conv-a"
          currentConversationId="conv-a"
          selectedProject={null}
          onSelectProject={onSelectProject}
          onNavigateDevice={navigate}
        />,
      )
      expect(rendered.container.querySelector('.kv-sidebar-groups')).toBe(scroller)
      expect(rendered.container.querySelector('.mt-1\\.5 > div')).toBe(listRoot)
      expect(scroller.scrollTop).toBe(240)
      expect(screen.getByRole('button', { name: localConv.title }).closest('.kv-conv-row')).toHaveClass('is-active')
      expect(screen.getAllByRole('button', { name: /对齐对话/ }).map(el => el.textContent)).toEqual(orderBefore)
      rendered.unmount()
    } finally {
      window.history.replaceState(null, '', '/')
      selectEnvironmentView('', true)
    }
  })

  it('does not let project group drag hijack a conversation click inside Projects when pointer jitters horizontally', async () => {
    const user = userEvent.setup()
    const { props, projectChat } = setup()
    const onSelectConversation = vi.fn()
    render(<Sidebar {...props} onSelectConversation={onSelectConversation} />)
    await user.click(await screen.findByRole('button', { name: '项目', current: false }))
    const convButton = await screen.findByRole('button', { name: projectChat.title })

    fireEvent.pointerDown(convButton, { button: 0, clientX: 50, clientY: 100 })
    // 8px horizontal jitter exceeds projectDrag's 5px threshold, but stays below conversationDrag's 12px vertical threshold.
    fireEvent.pointerMove(document, { clientX: 58, clientY: 101 })
    fireEvent.pointerUp(document)
    fireEvent.click(convButton)

    expect(onSelectConversation).toHaveBeenCalledOnce()
    expect(onSelectConversation).toHaveBeenCalledWith(projectChat.id, projectChat, { project: project1, set: null })
  })

})
