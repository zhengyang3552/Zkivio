// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { peerHandoffApi, peerLinksApi } from '../../api/peerHandoffContracts'
import { notifyError } from '../../components/appNoticeStore'
import { ConversationHandoffBanner, ThreadHandoffModal } from './ThreadHandoffModal'

vi.mock('../../components/appNoticeStore', () => ({
  notifyError: vi.fn(),
}))

describe('ThreadHandoffModal & ConversationHandoffBanner', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', '') }
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open') }
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
  })

  it('renders ThreadHandoffModal inside a native <dialog class="kv-modal"> and closes on Escape when idle', async () => {
    vi.spyOn(peerHandoffApi, 'options').mockResolvedValue({
      threadId: 'conv-1',
      canonicalRepoKey: null,
      remoteUrl: null,
      canPackGit: false,
      options: [],
    })
    vi.spyOn(peerHandoffApi, 'onChanged').mockResolvedValue(() => {})
    const onClose = vi.fn()

    render(
      <ThreadHandoffModal
        open
        conversationId="conv-1"
        conversationTitle="Refactor"
        lang="en"
        onClose={onClose}
      />,
    )

    const dialog = await screen.findByRole('dialog', { name: 'Continue on another machine' })
    expect(dialog.tagName).toBe('DIALOG')
    expect(dialog.className).toContain('kv-modal')

    fireEvent.keyDown(document, { key: 'Escape' })
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('reports unsupported pairing and missing peer URLs via notifyError instead of silently jumping', async () => {
    const onJump = vi.fn()
    vi.spyOn(peerLinksApi, 'mintClientPairing')
      .mockResolvedValueOnce({
        type: 'unsupported',
        environmentId: 'env-remote-missing',
        label: 'Studio Mac',
        urls: [],
        reason: 'relay_only',
        message: 'Peer relay does not support direct minting',
      })
      .mockResolvedValueOnce({
        type: 'credential',
        environmentId: 'env-remote-missing',
        label: 'Studio Mac',
        credential: 'code-123',
        urls: [],
        expiresAt: Date.now() + 60_000,
      })

    render(
      <ConversationHandoffBanner
        conversation={{
          id: 'conv-moved',
          moved_to: {
            handoffId: 'ho-1',
            movedToEnvironmentId: 'env-remote-missing',
            movedToLabel: 'Studio Mac',
            movedToThreadId: 'thread-remote-1',
            movedAt: Date.now(),
          },
        }}
        lang="en"
        onJumpToRemoteThread={onJump}
      />,
    )

    const jumpBtn = screen.getByTestId('conversation-jump-moved-btn')
    fireEvent.click(jumpBtn)
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith('Peer relay does not support direct minting'))
    expect(onJump).not.toHaveBeenCalled()

    vi.mocked(notifyError).mockClear()
    fireEvent.click(jumpBtn)
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith('Peer environment did not report a reachable URL'))
    expect(onJump).not.toHaveBeenCalled()
  })
})
