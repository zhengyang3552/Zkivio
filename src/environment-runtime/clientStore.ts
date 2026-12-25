import { clientPrivateStoreRead, clientPrivateStoreWrite, safeIsTauriRuntime, type KivioLinkManagedEndpoint } from '../api/environmentContracts'
import type { ConnectionCredential, EnvironmentId } from './model'

export interface StoredRelayDpopToken {
  readonly environmentId: EnvironmentId
  readonly accountId: string
  readonly label: string
  readonly relayUrl?: string
  readonly endpoint: KivioLinkManagedEndpoint
  readonly accessToken: string
  readonly expiresAtEpochMs: number
  readonly dpopThumbprint: string
}

export interface CredentialVault {
  getDirect(connectionId: string): Promise<ConnectionCredential | null>
  putDirect(connectionId: string, credential: ConnectionCredential, expected?: ConnectionCredential): Promise<void>
  removeDirect(connectionId: string, expected?: ConnectionCredential): Promise<void>
  getRelayToken(environmentId: EnvironmentId): Promise<StoredRelayDpopToken | null>
  putRelayToken(token: StoredRelayDpopToken): Promise<void>
  removeRelayToken(environmentId: EnvironmentId, expected?: StoredRelayDpopToken): Promise<void>
}

interface PersistedCredentialsPayload {
  readonly direct: Record<string, ConnectionCredential>
  readonly relay: Record<string, StoredRelayDpopToken>
}

// The native store replaces whole JSON documents. Serialize mutations per
// document so concurrent route renewals cannot overwrite one another.
export function serializeWrites() {
  let pending = Promise.resolve()
  return (write: () => Promise<void>) => {
    const operation = pending.then(write)
    pending = operation.catch(() => {})
    return operation
  }
}

export function createPersistentCredentialVault(): CredentialVault {
  return createCredentialVault(true)
}

export function createMemoryCredentialVault(): CredentialVault {
  return createCredentialVault(false)
}

function createCredentialVault(persistent: boolean): CredentialVault {
  const serialize = serializeWrites()
  let memory: PersistedCredentialsPayload = { direct: {}, relay: {} }
  let lastRead: string | undefined
  const useBrowser = persistent && typeof window !== 'undefined' && !safeIsTauriRuntime()
  // The credential document belongs to every tab. Read it *inside* the lock
  // instead of updating a cached copy that may contain other revoked sessions.
  const read = async (): Promise<PersistedCredentialsPayload> => {
    if (!persistent) return memory
    const raw = await clientPrivateStoreRead('credentials')
    if (raw === null) {
      lastRead = undefined
      memory = { direct: {}, relay: {} }
      return memory
    }
    // The renewal service coalesces requests by credential object identity.
    if (raw === lastRead) return memory
    let parsed: PersistedCredentialsPayload
    try {
      parsed = JSON.parse(raw) as PersistedCredentialsPayload
    } catch {
      // Some engines include part of the input in JSON syntax errors.
      throw new Error('Invalid saved environment credentials')
    }
    const isMap = (value: unknown) => value !== null && typeof value === 'object' && !Array.isArray(value)
    if (!isMap(parsed) || (parsed.direct !== undefined && !isMap(parsed.direct)) ||
      (parsed.relay !== undefined && !isMap(parsed.relay))) {
      throw new Error('Invalid saved environment credentials')
    }
    lastRead = raw
    memory = { direct: parsed.direct ?? {}, relay: parsed.relay ?? {} }
    return memory
  }

  const update = (mutate: (draft: PersistedCredentialsPayload) => void | false) => serialize(async () => {
    const save = async () => {
      const state = await read()
      const next = { direct: { ...state.direct }, relay: { ...state.relay } }
      if (mutate(next) === false) return
      if (persistent) {
        const raw = JSON.stringify(next)
        await clientPrivateStoreWrite('credentials', raw)
        lastRead = raw
      }
      memory = next
    }
    if (useBrowser && navigator.locks) await navigator.locks.request('kivio:credentials', save)
    else await save()
  })

  return {
    async getDirect(connectionId) {
      return (await read()).direct[connectionId] ?? null
    },
    putDirect: (id, credential, expected) => update(draft => {
      if (expected && JSON.stringify(draft.direct[id]) !== JSON.stringify(expected)) throw new DOMException('Pairing changed', 'AbortError')
      draft.direct[id] = credential
    }),
    removeDirect: (id, expected) => update(draft => {
      if (expected && JSON.stringify(draft.direct[id]) !== JSON.stringify(expected)) return false
      delete draft.direct[id]
    }),
    async getRelayToken(environmentId) {
      return (await read()).relay[environmentId] ?? null
    },
    putRelayToken: token => update(draft => { draft.relay[token.environmentId] = token }),
    removeRelayToken: (id, expected) => update(draft => {
      if (expected && JSON.stringify(draft.relay[id]) !== JSON.stringify(expected)) return false
      delete draft.relay[id]
    }),
  }
}
