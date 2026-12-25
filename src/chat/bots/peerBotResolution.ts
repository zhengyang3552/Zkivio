import { useContext } from 'react'
import { portableBotAvatar, type BotAvatar, type BotSummary } from '../../api/botContracts'
import type { ShellBotRow } from '../../environment-runtime/public/index'
import type { DeviceDirectory } from '../devices/DeviceWorkbenchData'
import { SidebarCatalogContext } from '../devices/useSidebarDevices'
import { resolveBotByRef, useBotsSnapshot } from './botsStore'

export interface PeerBotVisual {
  id?: string
  environmentId?: string
  name: string
  avatar: BotAvatar
  color?: string
}

export interface PeerBotLookupRef {
  id?: string | null
  name?: string | null
  homeConversationId?: string | null
  environmentId?: string | null
  /**
   * Set when the conversation/turn is known to belong to a remote Bot (e.g. `remote_bot:` or
   * a cross-device reply), enabling `<peer_label> · <bot_name>` prefix stripping across hosts.
   */
  remoteHint?: boolean
}

export function isRemoteBotConversationId(conversationId?: string | null): boolean {
  return Boolean(conversationId?.startsWith('remote_bot:'))
}

export function isRemotePeerBotId(peerBotId?: string | null): boolean {
  return Boolean(peerBotId && (peerBotId.startsWith('remote:') || peerBotId.startsWith('remote_bot:')))
}

export function parsePeerBotId(rawId?: string | null): {
  botId?: string
  environmentId?: string
  isRemote: boolean
} {
  const id = rawId?.trim()
  if (!id) return { isRemote: false }
  if (id.startsWith('remote:')) {
    const rest = id.slice('remote:'.length)
    const sep = rest.indexOf(':')
    if (sep > 0 && sep + 1 < rest.length) {
      return {
        environmentId: rest.slice(0, sep),
        botId: rest.slice(sep + 1),
        isRemote: true,
      }
    }
    return { isRemote: true }
  }
  if (id.startsWith('remote_bot:')) {
    return { isRemote: true }
  }
  if (id.startsWith('name:')) {
    return { isRemote: false }
  }
  return { botId: id, isRemote: false }
}

/**
 * Splits cross-device sender labels formatted by the host as `<peer_label> · <bot_name>`
 * (e.g. `"ZHY · 值班 SRE 巡检员"` -> `{ peerLabel: "ZHY", botName: "值班 SRE 巡检员" }`).
 */
export function stripRemotePeerLabelPrefix(rawName: string): { peerLabel?: string; botName: string } {
  const trimmed = rawName.trim()
  const sep = trimmed.indexOf(' · ')
  if (sep > 0 && sep + 3 < trimmed.length) {
    const peerLabel = trimmed.slice(0, sep).trim()
    const botName = trimmed.slice(sep + 3).trim()
    if (peerLabel && botName) {
      return { peerLabel, botName }
    }
  }
  return { botName: trimmed }
}

function matchShellBot(
  bots: readonly ShellBotRow[],
  ref: { id?: string | null; name?: string | null; homeConversationId?: string | null },
): ShellBotRow | undefined {
  if (ref.id) {
    const byId = bots.find((b) => b.id === ref.id)
    if (byId) return byId
  }
  if (ref.homeConversationId && !isRemoteBotConversationId(ref.homeConversationId)) {
    const byConv = bots.find((b) => b.homeConversationId === ref.homeConversationId)
    if (byConv) return byConv
  }
  const cleanName = ref.name?.trim().replace(/^@+/, '')
  if (cleanName) {
    const lower = cleanName.toLowerCase()
    return (
      bots.find((b) => b.name === cleanName || b.slug === cleanName)
      ?? bots.find((b) => b.name.toLowerCase() === lower || b.slug?.toLowerCase() === lower)
    )
  }
  return undefined
}

function toVisualFromLocal(bot: BotSummary): PeerBotVisual {
  return {
    id: bot.id,
    name: bot.name,
    avatar: bot.avatar,
    color: bot.color,
  }
}

function toVisualFromShell(bot: ShellBotRow, environmentId?: string): PeerBotVisual {
  return {
    id: bot.id,
    ...(environmentId ? { environmentId } : {}),
    name: bot.name,
    avatar: portableBotAvatar(bot.avatar),
    color: bot.color ?? undefined,
  }
}

function hostMatchesPeerLabel(host: DeviceDirectory, peerLabel: string): boolean {
  const lower = peerLabel.trim().toLowerCase()
  if (!lower) return false
  return host.label.trim().toLowerCase() === lower
    || Boolean(host.machine && host.machine.trim().toLowerCase() === lower)
}

function findBotInCatalog(
  catalog: readonly DeviceDirectory[] | undefined,
  ref: { id?: string | null; name?: string | null; homeConversationId?: string | null },
  preferredHostLabel?: string,
  preferredEnvironmentId?: string,
): PeerBotVisual | undefined {
  if (!catalog || catalog.length === 0) return undefined
  if (preferredEnvironmentId) {
    for (const host of catalog) {
      if (!host.snapshot?.bots.length || host.environmentId !== preferredEnvironmentId) continue
      const matched = matchShellBot(host.snapshot.bots, ref)
      if (matched) return toVisualFromShell(matched, host.environmentId)
    }
  }
  if (preferredHostLabel) {
    for (const host of catalog) {
      if (!host.snapshot?.bots.length || !hostMatchesPeerLabel(host, preferredHostLabel)) continue
      const matched = matchShellBot(host.snapshot.bots, ref)
      if (matched) return toVisualFromShell(matched, host.environmentId)
    }
  }
  for (const host of catalog) {
    if (!host.snapshot?.bots.length) continue
    const matched = matchShellBot(host.snapshot.bots, ref)
    if (matched) return toVisualFromShell(matched, host.environmentId)
  }
  return undefined
}

/**
 * Resolves a peer Bot's visual identity (avatar, color, clean display name) across both the
 * active device's `botsStore` and any connected devices in `SidebarCatalogContext`.
 */
export function resolvePeerBotVisual(
  localBots: readonly BotSummary[],
  catalog: readonly DeviceDirectory[] | undefined,
  ref: PeerBotLookupRef,
): PeerBotVisual | undefined {
  const parsedId = parsePeerBotId(ref.id)
  const bareId = parsedId.botId
  const preferredEnvId = ref.environmentId?.trim() || parsedId.environmentId
  const isRemoteHint = Boolean(ref.remoteHint || parsedId.isRemote || preferredEnvId)
  const rawName = ref.name?.trim() || undefined
  const safeHomeConv = isRemoteBotConversationId(ref.homeConversationId) ? undefined : ref.homeConversationId
  const stripped = rawName ? stripRemotePeerLabelPrefix(rawName) : undefined
  const hasPeerPrefix = Boolean(stripped?.peerLabel)

  if (preferredEnvId && catalog?.length) {
    const byEnv = findBotInCatalog(
      catalog,
      { id: bareId, name: hasPeerPrefix ? stripped?.botName : rawName },
      stripped?.peerLabel,
      preferredEnvId,
    )
    if (byEnv) return byEnv
  }

  if (hasPeerPrefix && stripped?.peerLabel && catalog?.length) {
    for (const host of catalog) {
      if (!host.snapshot?.bots.length || !hostMatchesPeerLabel(host, stripped.peerLabel)) continue
      const matched = matchShellBot(host.snapshot.bots, { id: bareId, name: stripped.botName })
      if (matched) return toVisualFromShell(matched, host.environmentId)
    }
  }

  if (isRemoteHint) {
    const exactRemote = findBotInCatalog(catalog, { id: bareId, name: rawName }, undefined, preferredEnvId)
    if (exactRemote) return exactRemote
    if (hasPeerPrefix && stripped) {
      const strippedRemote = findBotInCatalog(
        catalog,
        { id: bareId, name: stripped.botName },
        stripped.peerLabel,
        preferredEnvId,
      )
      if (strippedRemote) return strippedRemote
    }
    const exactLocal = resolveBotByRef(localBots, { id: bareId, name: rawName })
    if (exactLocal) return toVisualFromLocal(exactLocal)
    if (hasPeerPrefix && stripped) {
      const strippedLocal = resolveBotByRef(localBots, { id: bareId, name: stripped.botName })
      if (strippedLocal) return toVisualFromLocal(strippedLocal)
    }
    return undefined
  }

  const exactLocal = resolveBotByRef(localBots, {
    id: bareId,
    name: rawName,
    homeConversationId: safeHomeConv,
  })
  if (exactLocal) return toVisualFromLocal(exactLocal)

  const exactRemote = findBotInCatalog(catalog, {
    id: bareId,
    name: rawName,
    homeConversationId: safeHomeConv,
  })
  if (exactRemote) return exactRemote

  return undefined
}

export function usePeerBotSources(): {
  bots: readonly BotSummary[]
  catalog: readonly DeviceDirectory[] | undefined
} {
  const { bots } = useBotsSnapshot()
  const sidebarCatalog = useContext(SidebarCatalogContext)
  return { bots, catalog: sidebarCatalog?.catalog }
}
