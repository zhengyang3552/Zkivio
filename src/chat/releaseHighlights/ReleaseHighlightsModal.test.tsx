import { act, render, renderHook, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import * as tauriModule from '../../api/tauri'
import {
  __resetSettingsCacheForTest,
  getSettingsSnapshotCached,
} from '../../api/settingsCache'
import {
  __resetSharedAppUpdateStoreForTest,
  getSharedAppUpdateStore,
} from '../../settings/public/updates'
import { useChatUpdateExperience } from '../hooks/useChatUpdateExperience'
import {
  findPendingReleaseHighlight,
  matchesReleaseHighlightVersion,
  PREVIEW_RELEASE_HIGHLIGHT,
  type ReleaseHighlightEntry,
} from './catalog'
import { whatsNew408 } from './WhatsNew408'
import { whatsNew409 } from './WhatsNew409'
import { whatsNew410 } from './WhatsNew410'
import { ReleaseHighlightsModal } from './ReleaseHighlightsModal'

describe('ReleaseHighlights catalog & modal', () => {
  it('matches exact or minor-series versions and skips ordinary releases or already-seen IDs', () => {
    const entries: ReleaseHighlightEntry[] = [
      {
        id: 'release-4.1-major',
        version: '4.1.',
        slides: PREVIEW_RELEASE_HIGHLIGHT.slides,
      },
      {
        id: 'release-5.0-exact',
        version: '5.0.0',
        slides: PREVIEW_RELEASE_HIGHLIGHT.slides,
      },
    ]

    expect(matchesReleaseHighlightVersion('4.0.6', '4.1.')).toBe(false)
    expect(matchesReleaseHighlightVersion('4.1.0', '4.1.')).toBe(true)
    expect(matchesReleaseHighlightVersion('v4.1.3', '4.1.')).toBe(true)
    expect(matchesReleaseHighlightVersion('4.0.7', ['4.0.7', '4.1.'])).toBe(true)
    expect(matchesReleaseHighlightVersion('5.0.1', '5.0.0')).toBe(false)

    // 普通小版本无配置 → 不弹任何窗口
    expect(findPendingReleaseHighlight('4.0.7', [], entries)).toBeNull()
    // 升级到配置过的系列版本 → 命中
    expect(findPendingReleaseHighlight('4.1.2', [], entries)?.id).toBe('release-4.1-major')
    // 已读后不再弹出
    expect(findPendingReleaseHighlight('4.1.2', ['release-4.1-major'], entries)).toBeNull()
  })

  it('shows the new five-page tour once for 4.0.8, even after viewing 4.0.7', () => {
    const previous = 'release-post-4.0.6-flagship'
    expect(findPendingReleaseHighlight('4.0.7', [])?.id).toBe(previous)
    expect(findPendingReleaseHighlight('v4.0.8', [previous])).toBe(whatsNew408)
    expect(whatsNew408.slides).toHaveLength(5)
    expect(findPendingReleaseHighlight('4.0.8', [whatsNew408.id])).toBeNull()
  })

  it('shows the five-page 4.0.9 tour once after upgrading from 4.0.8', () => {
    const seen = ['release-post-4.0.6-flagship', whatsNew408.id]
    expect(findPendingReleaseHighlight('v4.0.9', seen)).toBe(whatsNew409)
    expect(whatsNew409.slides).toHaveLength(5)
    expect(findPendingReleaseHighlight('4.0.9', [...seen, whatsNew409.id])).toBeNull()
  })

  it('shows the five-page 4.1.0 tour once after upgrading from 4.0.9', () => {
    const seen = ['release-post-4.0.6-flagship', whatsNew408.id, whatsNew409.id]
    expect(findPendingReleaseHighlight('v4.1.0', seen)).toBe(whatsNew410)
    expect(whatsNew410.slides).toHaveLength(5)
    expect(findPendingReleaseHighlight('4.1.0', [...seen, whatsNew410.id])).toBeNull()
  })

  it('navigates the tour and opens remote access on the final page', async () => {
    // jsdom <dialog> polyfill if showModal is unimplemented
    if (!HTMLDialogElement.prototype.showModal) {
      HTMLDialogElement.prototype.showModal = function showModal() {
        this.setAttribute('open', '')
      }
      HTMLDialogElement.prototype.close = function close() {
        this.removeAttribute('open')
      }
    }

    const onClose = vi.fn()
    const onAction = vi.fn()
    render(
      <ReleaseHighlightsModal
        entry={whatsNew408}
        lang="zh"
        onClose={onClose}
        onAction={onAction}
      />,
    )

    expect(screen.getByText('换台设备，接着工作')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '下一步' }))
    expect(screen.getByText('给每个 Bot 配好专长')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: '第 3 页' }))
    expect(screen.getByText('在常用聊天软件里找 Bot')).toBeInTheDocument()
    await userEvent.keyboard('{ArrowRight}')
    expect(screen.getByText('把插件装到指定设备')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '下一步' }))
    expect(screen.getByText('追问细节，不打断主对话')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: '连接设备' }))
    expect(onAction).toHaveBeenCalledWith({ kind: 'settings', tab: 'remote' })
    expect(onClose).toHaveBeenCalledOnce()
  })
})

describe('useChatUpdateExperience', () => {
  beforeEach(() => {
    __resetSettingsCacheForTest()
    __resetSharedAppUpdateStoreForTest()
    vi.restoreAllMocks()
  })

  it('opens pending highlight once after upgrade, persists seen ID on close, and re-surfaces update card on chat-open-request', async () => {
    let openRequestHandler: (() => void) | null = null
    vi.spyOn(tauriModule, 'isTauriRuntime').mockReturnValue(true)
    vi.spyOn(tauriModule.api, 'getAppVersion').mockResolvedValue('4.1.0')
    vi.spyOn(tauriModule.api, 'onUpdateAvailable').mockResolvedValue(() => {})
    vi.spyOn(tauriModule.api, 'checkUpdate').mockResolvedValue({
      available: true,
      version: '4.2.0',
    })
    vi.spyOn(tauriModule.api, 'onChatOpenRequest').mockImplementation(async (listener) => {
      openRequestHandler = listener
      return () => {}
    })
    vi.spyOn(tauriModule.api, 'getSettings').mockResolvedValue({
      version: { epoch: 'e1', revision: 1 },
      settings: {
        onboardingStatus: 'completed',
        autoCheckUpdate: true,
        seenReleaseHighlights: [],
        favoriteModels: [],
      } as unknown as tauriModule.Settings,
    })
    const markSeenSpy = vi.spyOn(tauriModule.api, 'markReleaseHighlightsSeen').mockResolvedValue({
      version: { epoch: 'e1', revision: 2 },
      settings: {
        onboardingStatus: 'completed',
        autoCheckUpdate: true,
        seenReleaseHighlights: ['release-4.1'],
        favoriteModels: [],
      } as unknown as tauriModule.Settings,
    })

    const entries: ReleaseHighlightEntry[] = [
      {
        id: 'release-4.1',
        version: '4.1.0',
        slides: PREVIEW_RELEASE_HIGHLIGHT.slides,
      },
    ]

    window.location.hash = '#chat'
    const store = getSharedAppUpdateStore()
    const unsub = store.subscribe(() => {})

    const { result } = renderHook(() =>
      useChatUpdateExperience({
        chatView: 'conversation',
        onOpenSettingsTab: vi.fn(),
        entries,
      }),
    )

    await waitFor(() => {
      expect(result.current.activeHighlight?.id).toBe('release-4.1')
    })

    // 关闭更新弹窗 → 持久化已读 ID
    act(() => {
      result.current.closeHighlightModal()
    })
    await waitFor(() => {
      expect(markSeenSpy).toHaveBeenCalledWith(['release-4.1'])
    })
    expect((await getSettingsSnapshotCached()).settings.seenReleaseHighlights).toEqual(['release-4.1'])

    // 右下角更新浮卡：关闭后收到 chat-open-request（重新打开页面）应再次恢复显示
    expect(store.getSnapshot().status).toBe('available')
    act(() => {
      store.dismissCard()
    })
    expect(store.getSnapshot().cardDismissedForSession).toBe(true)

    act(() => {
      openRequestHandler?.()
    })
    expect(store.getSnapshot().cardDismissedForSession).toBe(false)

    unsub()
  })

  it('suppresses auto popup during first-run onboarding and marks current version highlight seen when onboarding exits', async () => {
    vi.spyOn(tauriModule, 'isTauriRuntime').mockReturnValue(true)
    vi.spyOn(tauriModule.api, 'getAppVersion').mockResolvedValue('4.1.0')
    vi.spyOn(tauriModule.api, 'onUpdateAvailable').mockResolvedValue(() => {})
    vi.spyOn(tauriModule.api, 'checkUpdate').mockResolvedValue({ available: false })
    vi.spyOn(tauriModule.api, 'onChatOpenRequest').mockResolvedValue(() => {})
    vi.spyOn(tauriModule.api, 'getSettings').mockResolvedValue({
      version: { epoch: 'e1', revision: 1 },
      settings: {
        onboardingStatus: 'pending',
        autoCheckUpdate: true,
        seenReleaseHighlights: [],
        favoriteModels: [],
      } as unknown as tauriModule.Settings,
    })
    const markSeenSpy = vi.spyOn(tauriModule.api, 'markReleaseHighlightsSeen').mockResolvedValue({
      version: { epoch: 'e1', revision: 2 },
      settings: {
        onboardingStatus: 'completed',
        autoCheckUpdate: true,
        seenReleaseHighlights: ['release-4.1'],
        favoriteModels: [],
      } as unknown as tauriModule.Settings,
    })

    const entries: ReleaseHighlightEntry[] = [
      {
        id: 'release-4.1',
        version: '4.1.0',
        slides: PREVIEW_RELEASE_HIGHLIGHT.slides,
      },
    ]

    const { result, rerender } = renderHook(
      ({ view }) =>
        useChatUpdateExperience({
          chatView: view,
          onOpenSettingsTab: vi.fn(),
          entries,
        }),
      { initialProps: { view: 'onboarding' } },
    )

    await waitFor(() => {
      expect(tauriModule.api.getAppVersion).toHaveBeenCalled()
    })
    expect(result.current.activeHighlight).toBeNull()

    act(() => {
      result.current.markOnboardingFinished()
    })
    rerender({ view: 'conversation' })

    await waitFor(() => {
      expect(markSeenSpy).toHaveBeenCalledWith(['release-4.1'])
    })
    expect(result.current.activeHighlight).toBeNull()
  })
})
