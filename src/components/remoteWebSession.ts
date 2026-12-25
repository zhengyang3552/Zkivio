import { createContext, useContext } from 'react'
import type { RemoteConnectionStatus } from '../api/remoteBridge'

type RemoteWebSession = {
  status: RemoteConnectionStatus
  busy: boolean
  error: string
  signOut: () => Promise<void>
}

// Only the authenticated web client has a browser session to sign out of.
export const RemoteWebSessionContext = createContext<RemoteWebSession | null>(null)

const statusLabels = {
  zh: { connecting: '正在连接', connected: '已连接', reconnecting: '正在重连' },
  en: { connecting: 'Connecting', connected: 'Connected', reconnecting: 'Reconnecting' },
}

export function useRemoteWebSession(lang: 'zh' | 'en') {
  const session = useContext(RemoteWebSessionContext)
  return session && { ...session, label: statusLabels[lang][session.status] }
}
