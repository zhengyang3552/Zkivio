// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { makeThumbnail } from './history'

describe('makeThumbnail', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  it('returns empty string when image decoding fails instead of persisting a revoked blob URL or full image', async () => {
    class FailingImage {
      onload: (() => void) | null = null
      onerror: (() => void) | null = null
      set src(_value: string) {
        queueMicrotask(() => this.onerror?.())
      }
    }
    vi.stubGlobal('Image', FailingImage)

    await expect(makeThumbnail('blob:https://app.local/dead-uuid', 96)).resolves.toBe('')
    await expect(makeThumbnail('data:image/png;base64,HUGE_RAW_IMAGE', 96)).resolves.toBe('')
  })

  it('returns empty string when canvas context is unavailable or toDataURL throws', async () => {
    class LoadedImage {
      width = 200
      height = 100
      onload: (() => void) | null = null
      onerror: (() => void) | null = null
      set src(_value: string) {
        queueMicrotask(() => this.onload?.())
      }
    }
    vi.stubGlobal('Image', LoadedImage)

    const createSpy = vi.spyOn(document, 'createElement')
    createSpy.mockImplementationOnce((() => ({
      width: 0,
      height: 0,
      getContext: () => null,
    })) as unknown as typeof document.createElement)
    await expect(makeThumbnail('data:image/png;base64,RAW', 96)).resolves.toBe('')

    createSpy.mockImplementationOnce((() => ({
      width: 0,
      height: 0,
      getContext: () => ({ drawImage: vi.fn() }),
      toDataURL: () => {
        throw new Error('tainted canvas')
      },
    })) as unknown as typeof document.createElement)
    await expect(makeThumbnail('data:image/png;base64,RAW', 96)).resolves.toBe('')
  })
})
