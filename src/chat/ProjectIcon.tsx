import { FolderIcon as Folder } from '../components/FileIcon'
import { useEffect, useState } from 'react'

import { environmentView } from '../api/environmentView'
import {
  deleteClientCache,
  isClientCacheIndexedDbAvailable,
  listClientCache,
  listClientCacheFallbackSync,
  readClientCache,
  readClientCacheFallbackSync,
  writeClientCache,
} from '../utils/clientCacheDb'
import { dockApi } from './dock/api'

// Rows mounting together share the read, and a resolved logo is reused briefly so switching
// tabs or re-rendering a long list does not re-read every project; after the window (or on
// cold restart from IndexedDB) a background revalidation still discovers a changed logo.
const ICON_REUSE_MS = 60_000
const PROJECT_ICON_SCHEMA_VERSION = 1
const PROJECT_ICON_THUMBNAIL_SIZE = 64
const PROJECT_ICON_MAX_DATA_URL_LENGTH = 64 * 1024

interface PersistedProjectIcon {
  readonly url: string
}

interface ResolvedIconEntry {
  readonly url: string | null
  readonly at: number
  readonly fromPersistence?: boolean
}

const pendingIcons = new Map<string, Promise<string | null>>()
const resolvedIcons = new Map<string, ResolvedIconEntry>()
let hydrationPromise: Promise<void> | null = null
let syncedFallback = false

function isValidPersistedProjectIcon(payload: unknown): payload is PersistedProjectIcon {
  if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) return false
  const candidate = payload as { url?: unknown }
  return (
    typeof candidate.url === 'string' &&
    candidate.url.startsWith('data:image/') &&
    candidate.url.length <= PROJECT_ICON_MAX_DATA_URL_LENGTH
  )
}

function hydrateIconsFromCache(): Promise<void> {
  if (!isClientCacheIndexedDbAvailable()) {
    if (!syncedFallback) {
      syncedFallback = true
      const rows = listClientCacheFallbackSync<PersistedProjectIcon>('project-favicon', {
        schemaVersion: PROJECT_ICON_SCHEMA_VERSION,
        validate: isValidPersistedProjectIcon,
      })
      for (const { key, entry } of rows) {
        if (!resolvedIcons.has(key)) {
          resolvedIcons.set(key, {
            url: entry.payload.url,
            at: entry.updatedAt,
            fromPersistence: true,
          })
        }
      }
    }
    return Promise.resolve()
  }

  if (!hydrationPromise) {
    hydrationPromise = listClientCache<PersistedProjectIcon>('project-favicon', {
      schemaVersion: PROJECT_ICON_SCHEMA_VERSION,
      validate: isValidPersistedProjectIcon,
    })
      .then((rows) => {
        for (const { key, entry } of rows) {
          if (!resolvedIcons.has(key)) {
            resolvedIcons.set(key, {
              url: entry.payload.url,
              at: entry.updatedAt,
              fromPersistence: true,
            })
          }
        }
      })
      .catch(() => {
        // Ignore unavailable IndexedDB; icons still load via dockApi.
      })
  }
  return hydrationPromise
}

function decodeBase64DataUrl(dataUrl: string): { mimeType: string; bytes: Uint8Array<ArrayBuffer> } | null {
  const match = /^data:(image\/[a-z0-9.+-]+);base64,([A-Za-z0-9+/=\s]+)$/i.exec(dataUrl)
  if (!match || typeof atob !== 'function') return null
  try {
    const binary = atob(match[2].replace(/\s+/g, ''))
    const buffer = new ArrayBuffer(binary.length)
    const bytes = new Uint8Array(buffer)
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i)
    }
    return { mimeType: match[1].toLowerCase(), bytes }
  } catch {
    return null
  }
}

async function downscaleRasterDataUrl(dataUrl: string): Promise<string | null> {
  if (typeof document === 'undefined' || typeof createImageBitmap !== 'function') return null
  const decoded = decodeBase64DataUrl(dataUrl)
  if (!decoded) return null

  let bitmap: ImageBitmap | null = null
  try {
    bitmap = await createImageBitmap(new Blob([decoded.bytes], { type: decoded.mimeType }))
    if (!bitmap || bitmap.width <= 0 || bitmap.height <= 0) return null

    const canvas = document.createElement('canvas')
    for (const targetSize of [PROJECT_ICON_THUMBNAIL_SIZE, PROJECT_ICON_THUMBNAIL_SIZE / 2]) {
      const scale = Math.min(1, targetSize / bitmap.width, targetSize / bitmap.height)
      canvas.width = Math.max(1, Math.round(bitmap.width * scale))
      canvas.height = Math.max(1, Math.round(bitmap.height * scale))
      const context = canvas.getContext('2d')
      if (!context) return null
      context.clearRect(0, 0, canvas.width, canvas.height)
      context.drawImage(bitmap, 0, 0, canvas.width, canvas.height)

      for (const candidate of [
        canvas.toDataURL('image/webp', 0.85),
        canvas.toDataURL('image/png'),
      ]) {
        if (
          typeof candidate === 'string' &&
          candidate.startsWith('data:image/') &&
          candidate.length <= PROJECT_ICON_MAX_DATA_URL_LENGTH
        ) {
          return candidate
        }
      }
    }
    return null
  } catch {
    return null
  } finally {
    bitmap?.close()
  }
}

async function prepareIconDataUrlForCache(dataUrl: string): Promise<string | null> {
  if (!dataUrl.startsWith('data:image/')) return null
  if (/^data:image\/svg\+xml(?:;|,)/i.test(dataUrl)) {
    return dataUrl.length <= PROJECT_ICON_MAX_DATA_URL_LENGTH ? dataUrl : null
  }
  const downscaled = await downscaleRasterDataUrl(dataUrl)
  if (downscaled) return downscaled
  return dataUrl.length <= PROJECT_ICON_MAX_DATA_URL_LENGTH ? dataUrl : null
}

function revalidateProjectIcon(
  workdir: string,
  key: string,
  environmentId: string,
): Promise<string | null> {
  let request = pendingIcons.get(key)
  if (!request) {
    request = (async () => {
      try {
        const fetched = await dockApi.projectIcon(workdir)
        if (!fetched) {
          resolvedIcons.set(key, { url: null, at: Date.now() })
          void deleteClientCache('project-favicon', key)
          return null
        }
        const cachedDataUrl = await prepareIconDataUrlForCache(fetched)
        const displayUrl = cachedDataUrl ?? fetched
        resolvedIcons.set(key, { url: displayUrl, at: Date.now() })
        if (cachedDataUrl) {
          void writeClientCache(
            'project-favicon',
            key,
            { url: cachedDataUrl } satisfies PersistedProjectIcon,
            {
              schemaVersion: PROJECT_ICON_SCHEMA_VERSION,
              environmentId,
            },
          )
        } else {
          void deleteClientCache('project-favicon', key)
        }
        return displayUrl
      } catch {
        // Preserve a previously cached icon on transient read failures.
        const existing = resolvedIcons.get(key)
        if (existing?.url) return existing.url
        resolvedIcons.set(key, { url: null, at: Date.now() })
        return null
      }
    })().finally(() => {
      pendingIcons.delete(key)
    })
    pendingIcons.set(key, request)
  }
  return request
}

// Kick off non-blocking startup hydration so icons are already in memory before mount.
void hydrateIconsFromCache()

export function ProjectIcon({ workdir, color, name }: { workdir?: string | null; color?: string | null; name?: string | null }) {
  const environmentId = environmentView().environmentId
  const key = JSON.stringify([environmentId, workdir])
  const [loaded, setLoaded] = useState<{ key: string; url: string } | null>(() => {
    if (!workdir) return null
    let cached = resolvedIcons.get(key)
    if (!cached && !isClientCacheIndexedDbAvailable()) {
      const persisted = readClientCacheFallbackSync<PersistedProjectIcon>('project-favicon', key, {
        schemaVersion: PROJECT_ICON_SCHEMA_VERSION,
        validate: isValidPersistedProjectIcon,
      })
      if (persisted?.payload.url) {
        cached = {
          url: persisted.payload.url,
          at: persisted.updatedAt,
          fromPersistence: true,
        }
        resolvedIcons.set(key, cached)
      }
    }
    if (!cached?.url) return null
    if (cached.fromPersistence || Date.now() - cached.at < ICON_REUSE_MS) {
      return { key, url: cached.url }
    }
    return null
  })

  useEffect(() => {
    if (!workdir) return
    let current = true

    const run = async () => {
      const immediate = resolvedIcons.get(key)
      if (immediate && !immediate.fromPersistence && Date.now() - immediate.at < ICON_REUSE_MS) {
        if (current) setLoaded(immediate.url ? { key, url: immediate.url } : null)
        return
      }

      if (immediate?.url) {
        if (current) setLoaded({ key, url: immediate.url })
      } else {
        await hydrateIconsFromCache()
        if (!current) return
        const hydrated = resolvedIcons.get(key)
        if (hydrated?.url) {
          setLoaded({ key, url: hydrated.url })
        } else {
          const persisted = await readClientCache<PersistedProjectIcon>('project-favicon', key, {
            schemaVersion: PROJECT_ICON_SCHEMA_VERSION,
            validate: isValidPersistedProjectIcon,
          })
          if (!current) return
          if (persisted?.payload.url) {
            if (!resolvedIcons.has(key)) {
              resolvedIcons.set(key, {
                url: persisted.payload.url,
                at: persisted.updatedAt,
                fromPersistence: true,
              })
            }
            setLoaded({ key, url: persisted.payload.url })
          }
        }
      }

      const freshUrl = await revalidateProjectIcon(workdir, key, environmentId)
      if (current) setLoaded(freshUrl ? { key, url: freshUrl } : null)
    }

    void run()
    return () => {
      current = false
    }
  }, [workdir, key, environmentId])

  return loaded?.key === key && loaded?.url
    ? (
        <img
          src={loaded.url}
          alt=""
          className="h-3.5 w-3.5 shrink-0 object-contain"
          onError={() => {
            resolvedIcons.delete(key)
            void deleteClientCache('project-favicon', key)
            setLoaded(null)
          }}
        />
      )
    : name?.trim()
      ? <ProjectInitial name={name} color={color} />
      : <Folder size={14} className="shrink-0" style={color ? { color } : undefined} aria-hidden="true" />
}

// 与集/助手同一组色；未设颜色的项目按名称稳定取色，同名始终同色。
const initialColors = ['#6A8FBD', '#2f6ff0', '#4F9D7A', '#8A6FBD', '#B7791F', '#5E8C6A', '#C2566B', '#3E8E9E']

function colorForName(name: string): string {
  let hash = 0
  for (const ch of name) hash = (hash * 31 + ch.codePointAt(0)!) >>> 0
  return initialColors[hash % initialColors.length]
}

/** 没有 logo 的项目：彩色小方块 + 名称首字（大写），列表里一眼能分清。 */
function ProjectInitial({ name, color }: { name: string; color?: string | null }) {
  const initial = (Array.from(name.trim())[0] ?? '').toUpperCase()
  return (
    <span
      className="grid size-3.5 shrink-0 place-items-center rounded-[4px] text-[9px] font-semibold leading-none text-white"
      style={{ backgroundColor: color || colorForName(name.trim()) }}
      aria-hidden="true"
    >
      {initial}
    </span>
  )
}
