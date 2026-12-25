import { render, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { environmentView } from '../api/environmentView'
import {
  readClientCache,
  resetClientCacheDbForTests,
  writeClientCache,
} from '../utils/clientCacheDb'
import { dockApi } from './dock/api'
import { ProjectIcon } from './ProjectIcon'

const SVG_ICON_A = 'data:image/svg+xml;base64,PHN2Zz48cmVjdC8+PC9zdmc+'
const SVG_ICON_B = 'data:image/svg+xml;base64,PHN2Zz48Y2lyY2xlLz48L3N2Zz4='
const PNG_ICON = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8/5+hHgAHggJ/PchI7wAAAABJRU5ErkJggg=='

afterEach(() => {
  resetClientCacheDbForTests()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

describe('ProjectIcon', () => {
  it('falls back to a colored initial when the project has no logo', async () => {
    const read = vi.spyOn(dockApi, 'projectIcon').mockResolvedValue(null)
    const { container } = render(<ProjectIcon workdir="/no-logo" name="kivio mobile" />)
    await waitFor(() => expect(read).toHaveBeenCalled())
    const badge = container.querySelector('span')!
    expect(badge).toHaveTextContent('K')
    expect(badge.style.backgroundColor).not.toBe('')
    expect(container.querySelector('img')).not.toBeInTheDocument()
  })

  it('uses the project color when set and keeps the same color for the same name', () => {
    const a = render(<ProjectIcon name="测试" color="#ff0000" />)
    expect(a.container.querySelector('span')).toHaveTextContent('测')
    expect(a.container.querySelector('span')!.style.backgroundColor).toBe('rgb(255, 0, 0)')
    const b = render(<ProjectIcon name="dsivio" />)
    const c = render(<ProjectIcon name="dsivio" />)
    expect(b.container.querySelector('span')!.style.backgroundColor)
      .toBe(c.container.querySelector('span')!.style.backgroundColor)
  })

  it('hydrates a persisted favicon immediately on mount and revalidates in the background', async () => {
    const workdir = '/repo-hydrated'
    const key = JSON.stringify([environmentView().environmentId, workdir])
    await writeClientCache('project-favicon', key, { url: SVG_ICON_A }, {
      schemaVersion: 1,
      environmentId: environmentView().environmentId,
      updatedAt: Date.now() - 10_000,
    })

    let resolveFresh!: (url: string | null) => void
    const read = vi.spyOn(dockApi, 'projectIcon').mockImplementation(
      () => new Promise<string | null>((resolve) => { resolveFresh = resolve }),
    )

    const { container } = render(<ProjectIcon workdir={workdir} name="Hydrated" />)
    // Zero-flicker: persisted icon is painted immediately before dockApi responds.
    const initialImg = container.querySelector('img')
    expect(initialImg).not.toBeNull()
    expect(initialImg).toHaveAttribute('src', SVG_ICON_A)
    await waitFor(() => expect(read).toHaveBeenCalledWith(workdir))

    // Background revalidation discovers a changed logo and updates both UI and persistence.
    resolveFresh(SVG_ICON_B)
    await waitFor(() => {
      expect(container.querySelector('img')).toHaveAttribute('src', SVG_ICON_B)
    })
    await waitFor(async () => {
      const persisted = await readClientCache<{ url: string }>('project-favicon', key, { schemaVersion: 1 })
      expect(persisted?.payload.url).toBe(SVG_ICON_B)
    })
  })

  it('downscales raster PNG icons via canvas before persisting and skips oversized SVGs', async () => {
    const workdirPng = '/repo-raster-downscale'
    const keyPng = JSON.stringify([environmentView().environmentId, workdirPng])
    const downscaledWebp = 'data:image/webp;base64,UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA='
    const close = vi.fn()
    vi.stubGlobal('createImageBitmap', vi.fn(async () => ({ width: 512, height: 512, close })))
    const drawImage = vi.fn()
    const clearRect = vi.fn()
    const origCreateElement = document.createElement.bind(document)
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      if (tagName.toLowerCase() === 'canvas') {
        return {
          width: 0,
          height: 0,
          getContext: () => ({ clearRect, drawImage }),
          toDataURL: () => downscaledWebp,
        } as unknown as HTMLCanvasElement
      }
      return origCreateElement(tagName)
    }) as typeof document.createElement)

    vi.spyOn(dockApi, 'projectIcon').mockResolvedValueOnce(PNG_ICON)
    const { container } = render(<ProjectIcon workdir={workdirPng} name="Raster" />)
    await waitFor(() => {
      expect(container.querySelector('img')).toHaveAttribute('src', downscaledWebp)
    })
    expect(drawImage).toHaveBeenCalled()
    expect(close).toHaveBeenCalled()
    await waitFor(async () => {
      const persisted = await readClientCache<{ url: string }>('project-favicon', keyPng, { schemaVersion: 1 })
      expect(persisted?.payload.url).toBe(downscaledWebp)
    })

    // Oversized SVG renders for the session but is not persisted into IndexedDB.
    const workdirHugeSvg = '/repo-huge-svg'
    const keyHugeSvg = JSON.stringify([environmentView().environmentId, workdirHugeSvg])
    const hugeSvg = `data:image/svg+xml;base64,${'A'.repeat(70 * 1024)}`
    vi.spyOn(dockApi, 'projectIcon').mockResolvedValueOnce(hugeSvg)
    const hugeView = render(<ProjectIcon workdir={workdirHugeSvg} name="Huge" />)
    await waitFor(() => {
      expect(hugeView.container.querySelector('img')).toHaveAttribute('src', hugeSvg)
    })
    expect(await readClientCache('project-favicon', keyHugeSvg, { schemaVersion: 1 })).toBeNull()
  })

  it('preserves a cached icon on transient error and deletes it when logo is confirmed removed', async () => {
    const workdirErr = '/repo-transient-err'
    const keyErr = JSON.stringify([environmentView().environmentId, workdirErr])
    await writeClientCache('project-favicon', keyErr, { url: SVG_ICON_A }, {
      schemaVersion: 1,
      environmentId: environmentView().environmentId,
    })
    vi.spyOn(dockApi, 'projectIcon').mockRejectedValueOnce(new Error('offline'))
    const errView = render(<ProjectIcon workdir={workdirErr} name="Offline" />)
    expect(errView.container.querySelector('img')).toHaveAttribute('src', SVG_ICON_A)
    await waitFor(() => expect(dockApi.projectIcon).toHaveBeenCalledWith(workdirErr))
    expect(errView.container.querySelector('img')).toHaveAttribute('src', SVG_ICON_A)
    expect((await readClientCache<{ url: string }>('project-favicon', keyErr, { schemaVersion: 1 }))?.payload.url).toBe(SVG_ICON_A)

    const workdirRemoved = '/repo-removed-logo'
    const keyRemoved = JSON.stringify([environmentView().environmentId, workdirRemoved])
    await writeClientCache('project-favicon', keyRemoved, { url: SVG_ICON_A }, {
      schemaVersion: 1,
      environmentId: environmentView().environmentId,
    })
    vi.spyOn(dockApi, 'projectIcon').mockResolvedValueOnce(null)
    const removedView = render(<ProjectIcon workdir={workdirRemoved} name="Removed" />)
    await waitFor(() => expect(removedView.container.querySelector('img')).toBeNull())
    expect(await readClientCache('project-favicon', keyRemoved, { schemaVersion: 1 })).toBeNull()
  })
})
