import { act, render } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

const crepeMocks = vi.hoisted(() => ({
  create: vi.fn<() => Promise<void>>(),
  destroy: vi.fn<() => Promise<void>>(),
  getMarkdown: vi.fn(() => ''),
}))

vi.mock('@milkdown/crepe', () => {
  class FakeCrepe {
    on = vi.fn()
    create = crepeMocks.create
    destroy = crepeMocks.destroy
    getMarkdown = crepeMocks.getMarkdown
  }
  return { Crepe: FakeCrepe, CrepeFeature: {} }
})

vi.mock('@milkdown/crepe/theme/common/style.css', () => ({}))
vi.mock('@milkdown/crepe/theme/frame.css', () => ({}))
vi.mock('@milkdown/crepe/theme/frame-dark.css', () => ({}))

import { MilkdownNoteEditor } from './NotesMilkdownEditor'

describe('MilkdownNoteEditor unmount cleanup', () => {
  afterEach(() => {
    vi.clearAllMocks()
  })

  it('swallows rejected crepe create and destroy promises on unmount without unhandled rejections', async () => {
    const unhandled: unknown[] = []
    const onUnhandled = (reason: unknown) => { unhandled.push(reason) }
    process.on('unhandledRejection', onUnhandled)
    try {
      // Case 1: create() rejects after unmount
      let rejectCreate!: (error: Error) => void
      crepeMocks.create.mockImplementationOnce(() => new Promise<void>((_res, rej) => { rejectCreate = rej }))
      crepeMocks.destroy.mockResolvedValueOnce(undefined)
      const first = render(
        <MilkdownNoteEditor initialMarkdown="hello" onChange={() => {}} flushMarkdownRef={{ current: null }} />,
      )
      first.unmount()
      await act(async () => {
        rejectCreate(new Error('crepe init aborted'))
        await Promise.resolve()
        await Promise.resolve()
      })

      // Case 2: create() resolves, then destroy() rejects during unmount cleanup
      crepeMocks.create.mockResolvedValueOnce(undefined)
      crepeMocks.destroy.mockRejectedValueOnce(new Error('crepe destroy failed'))
      const second = render(
        <MilkdownNoteEditor initialMarkdown="world" onChange={() => {}} flushMarkdownRef={{ current: null }} />,
      )
      await act(async () => { await Promise.resolve() })
      second.unmount()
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
