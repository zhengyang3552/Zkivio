import { environmentView, requireCurrentView, type EnvironmentView } from './environmentView'
// Tauri's injected methods are read-only. Route only Kivio calls, leaving
// native window APIs, plugin internals and the Remote Web adapter intact.
import { Channel, convertFileSrc as nativeFileSrc, invoke as nativeInvoke, type InvokeArgs, type InvokeOptions } from '@tauri-apps/api/core'
import { listen as nativeListen } from '@tauri-apps/api/event'

export type { UnlistenFn } from '@tauri-apps/api/event'

export interface DesktopIpc {
  invoke(
    cmd: string,
    args?: InvokeArgs,
    options?: InvokeOptions,
    owner?: EnvironmentView,
    pinnedOwner?: boolean,
  ): Promise<unknown>
  isEmbedded: () => boolean
  subscribeRemoteChat: (conversationId: string | null, receive: (payload: unknown) => void) => void
  listen: typeof nativeListen
  convertFileSrc: typeof nativeFileSrc
}

let desktop: DesktopIpc | undefined

export function bindDesktopIpc(bridge: DesktopIpc) {
  desktop = bridge
  return () => { if (desktop === bridge) desktop = undefined }
}

export function canUseHostDialogs() {
  return !desktop || desktop.isEmbedded()
}

/**
 * Explicitly invokes a physical-host or local-admin command on the local desktop host
 * (never redirected to a remote viewed environment).
 */
export function invokeLocalHost<T>(...args: Parameters<typeof nativeInvoke>): Promise<T> {
  return desktop ? desktop.invoke(...args) as Promise<T> : nativeInvoke<T>(...args)
}

export function invoke<T>(...args: Parameters<typeof nativeInvoke>): Promise<T> {
  return invokeLocalHost<T>(...args)
}

// A caller that crosses an await can bind this once before preparing the command.
// A retired route fails closed even if a different device has the same local ID.
export function entityInvokeFor(owner: EnvironmentView): typeof invoke {
  return <T>(...params: Parameters<typeof nativeInvoke>): Promise<T> => {
    try {
      requireCurrentView(owner)
      return desktop ? desktop.invoke(params[0], params[1], params[2], owner) as Promise<T> : nativeInvoke<T>(...params)
    } catch (error) {
      return Promise.reject(error)
    }
  }
}

export function pinnedEntityInvokeFor(owner: EnvironmentView): typeof invoke {
  return <T>(...params: Parameters<typeof nativeInvoke>): Promise<T> => {
    try {
      return desktop
        ? (desktop.invoke(params[0], params[1], params[2], owner, true) as Promise<T>)
        : nativeInvoke<T>(...params)
    } catch (error) {
      return Promise.reject(error)
    }
  }
}

let pinnedOwnerStack: EnvironmentView | null = null

export function withPinnedEnvironmentOwner<T>(owner: EnvironmentView, fn: () => T): T {
  const prev = pinnedOwnerStack
  pinnedOwnerStack = owner
  try {
    return fn()
  } finally {
    pinnedOwnerStack = prev
  }
}

export function invokeEntity<T>(...args: Parameters<typeof nativeInvoke>): Promise<T> {
  if (pinnedOwnerStack) {
    return pinnedEntityInvokeFor(pinnedOwnerStack)<T>(...args)
  }
  return entityInvokeFor(environmentView())<T>(...args)
}

export async function subscribeChatChannel(conversationId: string | null, receive: (payload: unknown) => void) {
  // Remote desktop sessions already carry ordered frames over WebSocket.
  // Only allocate a native callback when the host owns its lifetime.
  if (desktop && !desktop.isEmbedded()) return desktop.subscribeRemoteChat(conversationId, receive)
  const channel = new Channel<unknown>()
  channel.onmessage = receive
  await invokeEntity('chat_protocol_subscribe', { channel, conversationId })
}

export const listen: typeof nativeListen = (...args) => (desktop?.listen ?? nativeListen)(...args)

export const convertFileSrc: typeof nativeFileSrc = (path, protocol) =>
  (desktop?.convertFileSrc ?? nativeFileSrc)(path, protocol)
