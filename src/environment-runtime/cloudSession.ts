import {
  DEFAULT_KIVIO_LINK_PUBLIC_URL, clientPrivateStoreRead, clientPrivateStoreWrite, kivioLinkCloudApi, KivioLinkHttpError,
  type KivioLinkCloudUser,
} from '../api/environmentContracts'

export interface LinkCredentials {
  user: KivioLinkCloudUser
  relayUrl: string
  accessToken: string
  refreshToken?: string
  expiresAt?: string | number | null
  // Stable across rotations, different for every explicit sign-in.
  loginId?: string
}

export function parseLinkSession(raw: string | null): LinkCredentials | null {
  if (!raw) return null
  try {
    const data: LinkCredentials = JSON.parse(raw)
    if (!data?.user?.id || !data.accessToken) return null
    return { ...data, relayUrl: data.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL }
  } catch {
    return null
  }
}

export function sameLogin(a: LinkCredentials, b: LinkCredentials): boolean {
  return a.user.id === b.user.id && a.relayUrl === b.relayUrl &&
    (a.loginId ? a.loginId === b.loginId : a.accessToken === b.accessToken)
}

export async function withLinkLock(task: () => Promise<void>): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.locks) await navigator.locks.request('kivio:cloud-session', task)
  else await task()
}

function rejectedAccess(error: unknown) {
  return error instanceof KivioLinkHttpError && error.status === 401 && !error.dpopFailureReason &&
    (!error.reason || error.reason === 'invalid_bearer' || error.reason === 'invalid_token')
}

function expiredError() {
  return new KivioLinkHttpError({ status: 401, reason: 'invalid_bearer', message: 'Kivio Link sign-in expired' })
}

// Account tokens and the per-host DPoP tickets have independent lifetimes.
// A rotation does not change the owner of an existing connection.
export class LinkSession {
  private renewal?: Promise<void>
  expired = false

  constructor(
    readonly credentials: LinkCredentials,
    private readonly current: () => boolean,
    private readonly onExpired: () => void,
  ) {}

  private check() {
    if (!this.current()) throw new DOMException('Account changed', 'AbortError')
    if (this.expired) throw expiredError()
  }

  private expire(): never {
    this.check()
    this.expired = true
    this.onExpired()
    throw expiredError()
  }

  private renew(rejected: string): Promise<void> {
    this.check()
    const session = this.credentials
    if (session.accessToken !== rejected) return Promise.resolve()
    if (this.renewal) return this.renewal
    if (!session.refreshToken) this.expire()

    this.renewal = withLinkLock(async () => {
      this.check()
      // Another window may already have exchanged the single-use refresh token.
      const stored = parseLinkSession(await clientPrivateStoreRead('cloud_session'))
      this.check()
      if (!stored || !sameLogin(session, stored)) throw new DOMException('Account changed', 'AbortError')
      if (stored.accessToken !== rejected) {
        Object.assign(session, stored)
        return
      }
      if (!stored.refreshToken) this.expire()
      let issued
      try {
        issued = await kivioLinkCloudApi.refreshSession({
          relayUrl: stored.relayUrl, refreshToken: stored.refreshToken,
        }, AbortSignal.timeout(15_000))
      } catch (error) {
        if (error instanceof KivioLinkHttpError &&
          (error.code === 'invalid_grant' || error.reason === 'invalid_grant')) this.expire()
        throw error
      }
      this.check()
      const next = {
        ...session, accessToken: issued.accessToken, refreshToken: issued.refreshToken,
        expiresAt: Date.now() + issued.expiresIn * 1000,
      }
      // Keep the new pair usable in memory even if the private store is full.
      Object.assign(session, next)
      await clientPrivateStoreWrite('cloud_session', JSON.stringify(next))
    }).finally(() => { this.renewal = undefined })
    return this.renewal
  }

  async authorize<T>(operation: (token: string) => Promise<T>): Promise<T> {
    this.check()
    const session = this.credentials
    const until = typeof session.expiresAt === 'string' ? Date.parse(session.expiresAt) : session.expiresAt
    if (this.renewal) await this.renewal
    else if (until && until <= Date.now() + (session.refreshToken ? 90_000 : 0)) {
      await this.renew(session.accessToken)
    }
    this.check()
    const token = session.accessToken
    try {
      return await operation(token)
    } catch (error) {
      // Only retry an account-level rejection. Never replay an ambiguous write.
      if (!rejectedAccess(error)) throw error
      await this.renew(token)
      this.check()
      try {
        return await operation(session.accessToken)
      } catch (retryError) {
        if (rejectedAccess(retryError)) this.expire()
        throw retryError
      }
    }
  }
}
