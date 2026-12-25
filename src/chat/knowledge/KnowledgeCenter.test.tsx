import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { Settings } from '../../api/tauri'
import { dismissNotice, getNotices } from '../../components/appNoticeStore'
import { LangContext } from '../../components/i18n'
import { render } from '../../test/renderWithNotices'
import type { KnowledgeDocument, KnowledgeLibrary } from './knowledgeBase'

const mocks = vi.hoisted(() => ({
  libraries: [] as KnowledgeLibrary[],
  listLibraries: vi.fn(),
  listDocuments: vi.fn(),
  onKbIndex: vi.fn(),
  getSettingsCached: vi.fn(),
  updateSettingsCached: vi.fn(),
}))

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => false,
  api: {},
}))

vi.mock('../../api/environmentDialog', () => ({ open: vi.fn() }))
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: vi.fn() }))
vi.mock('../../data/useModelDatabase', () => ({ useModelDatabase: () => {} }))

vi.mock('../../api/settingsCache', () => ({
  getSettingsCached: mocks.getSettingsCached,
  updateSettingsCached: mocks.updateSettingsCached,
}))

vi.mock('../../settings/public/knowledge', () => ({
  KnowledgeRagPanel: ({
    kbConfig,
    onChangeKbConfig,
  }: {
    kbConfig?: { topK?: number }
    onChangeKbConfig: (next: { topK?: number }) => void
  }) => (
    <div>
      <span data-testid="rag-topk">{kbConfig?.topK ?? 5}</span>
      <button type="button" onClick={() => onChangeKbConfig({ ...kbConfig, topK: 12 })}>
        Bump topK
      </button>
    </div>
  ),
}))

vi.mock('./RetrievalTestPanel', () => ({ RetrievalTestPanel: () => null }))

vi.mock('./knowledgeBase', () => ({
  kbCreateLibrary: vi.fn(),
  kbDeleteDocument: vi.fn(),
  kbDeleteLibrary: vi.fn(),
  kbImportUrl: vi.fn(),
  kbListDocuments: mocks.listDocuments,
  kbListLibraries: mocks.listLibraries,
  kbRenameLibrary: vi.fn(),
  kbReindexLibrary: vi.fn(),
  kbSetEmbedBatchSize: vi.fn(),
  kbUpdateEmbedding: vi.fn(),
  kbUploadDocument: vi.fn(),
  onKbIndex: mocks.onKbIndex,
}))

import { KnowledgeCenter } from './KnowledgeCenter'

function makeLibrary(id: string, name: string): KnowledgeLibrary {
  return {
    id,
    name,
    embeddingProviderId: 'p1',
    embeddingModel: 'text-embedding-3-small',
    embeddingDim: 1536,
    docCount: 1,
    chunkCount: 2,
    createdAt: 1,
    updatedAt: 1,
  }
}

function makeDoc(id: string, name: string): KnowledgeDocument {
  return {
    id,
    name,
    hash: `hash-${id}`,
    sizeBytes: 128,
    chunkCount: 2,
    status: 'ready',
    createdAt: 1,
  }
}

function makeSettings(topK = 5): Settings {
  return {
    providers: [],
    chatTools: { nativeTools: { knowledgeSearch: true } },
    knowledgeBase: { topK },
    documentProcessing: { providers: [] },
  } as unknown as Settings
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('KnowledgeCenter async races, settings rollback & cleanup', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    getNotices().forEach((notice) => dismissNotice(notice.id))
    mocks.libraries = [makeLibrary('kb-a', 'Alpha Docs'), makeLibrary('kb-b', 'Beta Docs')]
    mocks.listLibraries.mockResolvedValue(mocks.libraries)
    mocks.listDocuments.mockResolvedValue([])
    mocks.onKbIndex.mockResolvedValue(() => {})
    mocks.getSettingsCached.mockResolvedValue(makeSettings(5))
    mocks.updateSettingsCached.mockImplementation(async (mutate: (s: Settings) => Settings) => mutate(makeSettings(5)))
  })

  it('ignores stale refreshDocs responses after switching knowledge bases', async () => {
    const docsA = deferred<KnowledgeDocument[]>()
    const docsB = deferred<KnowledgeDocument[]>()
    mocks.listDocuments.mockImplementation((kbId: string) => {
      if (kbId === 'kb-a') return docsA.promise
      return docsB.promise
    })

    render(
      <LangContext.Provider value="zh">
        <KnowledgeCenter />
      </LangContext.Provider>,
    )

    fireEvent.click(await screen.findByText('Alpha Docs'))
    await waitFor(() => expect(mocks.listDocuments).toHaveBeenCalledWith('kb-a'))

    // Go back and immediately switch to Beta Docs before Alpha's docs finish loading
    fireEvent.click(screen.getByRole('button', { name: '全部知识库' }))
    fireEvent.click(await screen.findByText('Beta Docs'))
    await waitFor(() => expect(mocks.listDocuments).toHaveBeenCalledWith('kb-b'))

    // Beta resolves first, then Alpha's stale request resolves later
    await act(async () => {
      docsB.resolve([makeDoc('doc-b', 'beta-guide.md')])
    })
    expect(await screen.findByText('beta-guide.md')).toBeInTheDocument()

    await act(async () => {
      docsA.resolve([makeDoc('doc-a', 'alpha-stale.md')])
    })
    expect(screen.getByText('beta-guide.md')).toBeInTheDocument()
    expect(screen.queryByText('alpha-stale.md')).toBeNull()
  })

  it('rolls back optimistic settings and notifies error when persistSettingsPatch fails', async () => {
    mocks.updateSettingsCached.mockRejectedValueOnce(new Error('rag persist failed'))
    render(
      <LangContext.Provider value="zh">
        <KnowledgeCenter />
      </LangContext.Provider>,
    )

    fireEvent.click(await screen.findByRole('tab', { name: 'RAG 设置' }))
    expect(await screen.findByTestId('rag-topk')).toHaveTextContent('5')

    fireEvent.click(screen.getByRole('button', { name: 'Bump topK' }))
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('rag persist failed'))
    await waitFor(() => expect(screen.getByTestId('rag-topk')).toHaveTextContent('5'))
  })

  it('does not trigger unhandled rejection when onKbIndex setup rejects', async () => {
    const unhandled: unknown[] = []
    const onUnhandled = (reason: unknown) => { unhandled.push(reason) }
    process.on('unhandledRejection', onUnhandled)
    try {
      mocks.onKbIndex.mockRejectedValueOnce(new Error('event bridge unavailable'))
      const view = render(
        <LangContext.Provider value="zh">
          <KnowledgeCenter />
        </LangContext.Provider>,
      )
      await screen.findByText('Alpha Docs')
      view.unmount()
      await act(async () => {
        await Promise.resolve()
        await Promise.resolve()
      })
      expect(unhandled).toEqual([])
    } finally {
      process.off('unhandledRejection', onUnhandled)
    }
  })
})
