// @vitest-environment jsdom
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { GitPanel } from './GitPanel'
import { dockApi } from './api'
import { confirmDialog } from '../../components/dialogQueue'
import { notifyError } from '../../components/appNoticeStore'
import { AppNoticeHost } from '../../components/AppNotice'
import type { GitRepoState } from '../../api/dockContracts'

vi.mock('../../components/dialogQueue', () => ({ confirmDialog: vi.fn(async () => true) }))
vi.mock('../../components/appNoticeStore', async () => {
  const actual = await vi.importActual<typeof import('../../components/appNoticeStore')>('../../components/appNoticeStore')
  return {
    ...actual,
    notifyError: vi.fn(),
  }
})
vi.mock('./useDockCapabilities', () => ({
  useDockCapabilities: () => ({ gitWrite: true, loading: false }),
}))
vi.mock('./workspaceActivity', () => ({
  workspaceActivity: { isAvailable: () => true, subscribe: () => () => {} },
}))
vi.mock('./api', () => ({
  dockApi: {
    gitStatus: vi.fn(),
    gitDiffStat: vi.fn(async () => ({ files: [] })),
    gitDiscard: vi.fn(),
    gitStage: vi.fn(),
    gitBranches: vi.fn(async () => ({ branches: [] })),
  },
}))

const readyState: GitRepoState = {
  status: 'ready',
  repoRoot: '/repo',
  head: 'main',
  upstream: null,
  ahead: 0,
  behind: 0,
  stashCount: 0,
  entries: [{
    path: 'src/app.ts',
    oldPath: null,
    kind: 'file',
    staged: false,
    conflicted: false,
    untracked: false,
    indexStatus: ' ',
    worktreeStatus: 'M',
  }],
  error: null,
}

describe('GitPanel error handling and confirmDialog migration', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(dockApi.gitStatus).mockResolvedValue(readyState)
    vi.mocked(dockApi.gitDiscard).mockResolvedValue({ ok: true, state: { ...readyState, entries: [] }, stdout: '', stderr: '', message: '' })
  })

  afterEach(() => {
    vi.clearAllMocks()
  })

  it('uses global confirmDialog before discarding changes and reports mutation errors via notifyError', async () => {
    vi.mocked(confirmDialog).mockResolvedValueOnce(false).mockResolvedValueOnce(true)
    vi.mocked(dockApi.gitDiscard).mockResolvedValueOnce({ ok: false, state: readyState, stdout: '', stderr: 'discard blocked', message: '' })

    render(<GitPanel workdir="/repo" active lang="zh" />)
    await screen.findByText('src/app.ts')

    const discardBtn = screen.getByRole('button', { name: '丢弃更改' })
    fireEvent.click(discardBtn)
    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    expect(dockApi.gitDiscard).not.toHaveBeenCalled()

    fireEvent.click(discardBtn)
    await waitFor(() => expect(dockApi.gitDiscard).toHaveBeenCalledWith('/repo', 'src/app.ts', null))
    await waitFor(() => expect(notifyError).toHaveBeenCalledWith('discard blocked'))
  })

  it('surfaces initial git status errors through ErrorNotice instead of a custom inline banner', async () => {
    vi.mocked(dockApi.gitStatus).mockRejectedValueOnce(new Error('git binary missing'))
    render(<><GitPanel workdir="/repo" active lang="zh" /><AppNoticeHost lang="zh" /></>)
    expect(await screen.findByText('git binary missing')).toBeInTheDocument()
    expect(notifyError).not.toHaveBeenCalled()
  })
})
