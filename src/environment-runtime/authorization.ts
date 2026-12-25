import {
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  desktopPinnedTlsApi,
  KivioLinkHttpError,
  kivioLinkCloudApi,
  normalizeTlsFingerprint,
  primaryLocalProof,
  safeIsTauriRuntime,
  type DesktopPinnedTlsProxyInfo,
  type ExecutionEnvironmentDescriptor,
} from '../api/environmentContracts'
import type { CredentialVault, StoredRelayDpopToken } from './clientStore'
import { recordServerClock } from './clock'
import {
  connectDeviceVerificationCode,
  createDpopProof,
  loadOrCreateDpopProofKey,
  type DpopProofKey,
} from './dpop'
import {
  classifyDirectAddress,
  joinBaseUrlPath,
  normalizeBaseUrl,
  toHttpOriginUrl,
  toWebSocketBaseUrl,
} from './hostClassification'
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS,
  type ConnectionAttemptError,
  type ConnectionCredential,
  type DirectDpopConnection,
  type EnvironmentId,
  type PreparedHttpAuthorization,
} from './model'

export const OAUTH_TOKEN_EXCHANGE_GRANT = 'urn:ietf:params:oauth:grant-type:token-exchange'
export const OAUTH_DPOP_RENEWAL_GRANT = 'urn:kivio:params:oauth:grant-type:dpop-renewal'
export const OAUTH_BOOTSTRAP_TOKEN_TYPE = 'urn:kivio:params:oauth:token-type:environment-bootstrap'
export const OAUTH_ACCESS_TOKEN_TYPE = 'urn:ietf:params:oauth:token-type:access_token'

const CHECKED_DESCRIPTOR_TTL_MS = 5_000
const NEARBY_DESCRIPTOR_TIMEOUT_MS = 2_500
const DEFAULT_HTTP_TIMEOUT_MS = 10_000
const CACHED_SOCKET_TICKET_TIMEOUT_MS = 3_000

export interface CloudSessionIdentity {
  readonly generation?: number
  readonly accountId: string
  readonly email: string
  readonly accessToken: string
  readonly relayUrl: string
}

function sameCloudSession(a: CloudSessionIdentity, b: CloudSessionIdentity | null): boolean {
  return !!b && a.accountId === b.accountId && a.relayUrl === b.relayUrl &&
    a.generation === b.generation && (a.generation !== undefined || a.accessToken === b.accessToken)
}

export interface AuthorizedEndpointResult {
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly httpBaseUrl: string
  readonly dpopBaseUrl?: string
  readonly tlsFingerprint?: string
  readonly pinnedTlsProxyId?: string
  readonly socketUrl: string
  readonly httpAuthorization: PreparedHttpAuthorization
  readonly descriptor: ExecutionEnvironmentDescriptor
}

export function pinnedTlsProxyCacheKey(
  remoteHttpBaseUrl: string,
  tlsFingerprint: string,
): string | null {
  const normalizedFp = normalizeTlsFingerprint(tlsFingerprint)
  if (!normalizedFp) return null
  try {
    return `${normalizeBaseUrl(remoteHttpBaseUrl)}#${normalizedFp}`
  } catch {
    return null
  }
}

function descriptorCacheKey(httpBaseUrl: string, tlsFingerprint?: string): string {
  const normalized = normalizeBaseUrl(httpBaseUrl)
  const fp = normalizeTlsFingerprint(tlsFingerprint)
  return fp ? `${normalized}#${fp}` : normalized
}

function isLocalProxyTransportFailure(error: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) return false
  if (error instanceof ConnectionBlockedError) return false
  if (error instanceof ConnectionTransientError) {
    return error.reason === 'network' || error.reason === 'transport' || error.reason === 'timeout'
  }
  return true
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function isNearbyUrl(httpBaseUrl: string): boolean {
  try {
    const kind = classifyDirectAddress(new URL(httpBaseUrl).hostname)
    return kind === 'loopback' || kind === 'lan'
  } catch {
    return false
  }
}

async function fetchWithTimeout(
  url: string,
  init: RequestInit,
  timeoutMs: number,
  fetchImpl: typeof fetch,
): Promise<Response> {
  const controller = new AbortController()
  const externalSignal = init.signal
  externalSignal?.throwIfAborted()
  const onExternalAbort = () => controller.abort()
  externalSignal?.addEventListener('abort', onExternalAbort, { once: true })
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  try {
    return await fetchImpl(url, { ...init, signal: controller.signal })
  } finally {
    clearTimeout(timer)
    externalSignal?.removeEventListener('abort', onExternalAbort)
  }
}

function parseServerTimeFromResponse(res: Response, body: Record<string, unknown>): number | undefined {
  if (typeof body.serverTimeMs === 'number' && Number.isFinite(body.serverTimeMs)) {
    return body.serverTimeMs
  }
  if (typeof body.server_time_ms === 'number' && Number.isFinite(body.server_time_ms)) {
    return body.server_time_ms
  }
  const header = res.headers.get('x-kivio-server-time-ms') ?? res.headers.get('X-Kivio-Server-Time-Ms')
  if (header) {
    const parsed = Number(header)
    if (Number.isFinite(parsed)) return parsed
  }
  return undefined
}

export async function fetchEnvironmentDescriptor(input: {
  readonly httpBaseUrl: string
  readonly timeoutMs?: number
  readonly fetchImpl?: typeof fetch
  readonly signal?: AbortSignal
}): Promise<ExecutionEnvironmentDescriptor> {
  const fetchFn = input.fetchImpl ?? fetch
  const url = joinBaseUrlPath(input.httpBaseUrl, '/api/v1/descriptor')
  const requestedAtMs = Date.now()
  let res: Response
  try {
    res = await fetchWithTimeout(
      url,
      { method: 'GET', cache: 'no-store', signal: input.signal },
      input.timeoutMs ?? NEARBY_DESCRIPTOR_TIMEOUT_MS,
      fetchFn,
    )
  } catch (cause) {
    const isAbort = cause instanceof Error && cause.name === 'AbortError'
    throw new ConnectionTransientError({
      reason: isAbort ? 'timeout' : 'network',
      detail: isAbort ? 'Descriptor probe timed out.' : `Could not reach ${input.httpBaseUrl}`,
      hop: 'server',
      failureCause: isAbort ? 'timeout' : 'origin_unreachable',
    })
  }
  if (!res.ok) {
    throw new ConnectionTransientError({
      reason: 'endpoint-unavailable',
      detail: `Descriptor returned HTTP ${res.status}`,
      httpStatus: res.status,
      hop: 'server',
      failureCause: 'invalid_response',
    })
  }
  const raw: unknown = await res.json().catch(() => null)
  if (!isRecord(raw) || typeof raw.environmentId !== 'string' || !raw.environmentId.trim()) {
    throw new ConnectionTransientError({
      reason: 'endpoint-unavailable',
      detail: 'Invalid descriptor payload from host.',
      hop: 'server',
      failureCause: 'invalid_response',
    })
  }
  const receivedAtMs = Date.now()
  const serverTimeMs = parseServerTimeFromResponse(res, raw)
  if (serverTimeMs !== undefined) {
    recordServerClock(raw.environmentId, { serverTimeMs, requestedAtMs, receivedAtMs })
  }
  const platformRaw = isRecord(raw.platform) ? raw.platform : { os: 'unknown', arch: 'other' }
  return {
    environmentId: raw.environmentId,
    label: typeof raw.label === 'string' && raw.label.trim() ? raw.label : raw.environmentId,
    serverVersion: typeof raw.serverVersion === 'string' ? raw.serverVersion : 'unknown',
    protocolVersion:
      typeof raw.protocolVersion === 'number'
        ? raw.protocolVersion
        : typeof raw.orchestrationProtocolVersion === 'number'
          ? raw.orchestrationProtocolVersion
          : 1,
    dbMigration:
      typeof raw.dbMigration === 'string' || typeof raw.dbMigration === 'number'
        ? raw.dbMigration
        : typeof raw.databaseMigration === 'string' || typeof raw.databaseMigration === 'number'
          ? raw.databaseMigration
          : null,
    platform: {
      os: typeof platformRaw.os === 'string' ? platformRaw.os : 'unknown',
      arch: typeof platformRaw.arch === 'string' ? platformRaw.arch : 'other',
      machine: typeof platformRaw.machine === 'string' ? platformRaw.machine : null,
    },
    alwaysOn: typeof raw.alwaysOn === 'boolean' ? raw.alwaysOn : undefined,
    directEndpoints: Array.isArray(raw.directEndpoints)
      ? (raw.directEndpoints as ExecutionEnvironmentDescriptor['directEndpoints'])
      : undefined,
    capabilities: isRecord(raw.capabilities) ? raw.capabilities : {},
  }
}

function mapHostAuthHttpError(
  status: number,
  body: Record<string, unknown>,
  via: 'relay' | 'direct',
  hostLabel: string,
  thumbprint: string,
): ConnectionAttemptError {
  const traceId =
    typeof body.traceId === 'string'
      ? body.traceId
      : typeof body.trace_id === 'string'
        ? body.trace_id
        : undefined
  const errorCode =
    typeof body.error === 'string'
      ? body.error
      : typeof body.reason === 'string'
        ? body.reason
        : typeof body.code === 'string'
          ? body.code
          : ''
  const dpopReason =
    typeof body.dpopFailureReason === 'string'
      ? body.dpopFailureReason
      : typeof body.dpop_failure_reason === 'string'
        ? body.dpop_failure_reason
        : typeof body.failureReason === 'string'
          ? body.failureReason
          : undefined

  if (status === 403 && errorCode === 'approval_pending') {
    const verificationCode =
      typeof body.verificationCode === 'string' && body.verificationCode
        ? body.verificationCode
        : connectDeviceVerificationCode(thumbprint)
    return new ConnectionTransientError({
      reason: 'approval-pending',
      detail: `Approve this device on ${hostLabel} (code ${verificationCode}).`,
      verificationCode,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
      failureCause: 'approval_pending',
    })
  }

  if (dpopReason === 'clock_skew' || errorCode === 'clock_skew') {
    return new ConnectionBlockedError({
      reason: 'authentication',
      detail: "This device's clock is skewed relative to the host.",
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
      failureCause: 'clock_skew',
    })
  }

  if (errorCode === 'session_revoked') {
    return new ConnectionBlockedError({
      reason: 'authentication',
      detail: `Access to ${hostLabel} was revoked.`,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
      failureCause: 'session_revoked',
    })
  }

  if (
    errorCode === 'session_expired' ||
    (status === 401 &&
      (errorCode === 'session_expired_or_revoked' ||
        errorCode === 'invalid_or_expired_token'))
  ) {
    return new ConnectionBlockedError({
      reason: 'authentication',
      detail: `Session on ${hostLabel} expired.`,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
      failureCause: 'session_expired',
    })
  }

  if (
    via === 'relay' &&
    status === 401 &&
    (errorCode === 'invalid_credential' ||
      errorCode === 'already_used' ||
      body.reason === 'invalid_credential' ||
      body.reason === 'already_used')
  ) {
    return new ConnectionTransientError({
      reason: 'remote-unavailable',
      detail: `Bootstrap credential for ${hostLabel} was rejected or already used.`,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
    })
  }

  if (
    errorCode === 'invalid_dpop' ||
    errorCode === 'invalid_dpop_proof' ||
    dpopReason !== undefined
  ) {
    return new ConnectionBlockedError({
      reason: 'authentication',
      detail: `${hostLabel} rejected this device's DPoP proof.`,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
      failureCause: 'dpop_proof_rejected',
    })
  }

  if (status === 401 || status === 403) {
    return new ConnectionBlockedError({
      reason: status === 403 ? 'permission' : 'authentication',
      detail:
        typeof body.message === 'string'
          ? body.message
          : typeof body.error === 'string'
            ? body.error
            : `${hostLabel} rejected authentication (HTTP ${status}).`,
      traceId,
      httpStatus: status,
      hop: 'server',
      via,
    })
  }

  return new ConnectionTransientError({
    reason: 'remote-unavailable',
    detail: `Host returned HTTP ${status}.`,
    traceId,
    httpStatus: status,
    hop: via === 'relay' ? 'tunnel' : 'server',
    via,
  })
}

function mapRelayCloudError(error: unknown): ConnectionAttemptError {
  if (error instanceof ConnectionTransientError || error instanceof ConnectionBlockedError) {
    return error
  }
  if (error instanceof KivioLinkHttpError) {
    if (error.dpopFailureReason === 'clock_skew') {
      return new ConnectionBlockedError({
        reason: 'authentication',
        detail: "This device's clock is off.",
        httpStatus: error.status,
        traceId: error.traceId,
        hop: 'relay',
        via: 'relay',
        failureCause: 'clock_skew',
      })
    }
    if (error.reason === 'invalid_dpop' || error.dpopFailureReason) {
      return new ConnectionBlockedError({
        reason: 'authentication',
        detail: 'Kivio Link rejected this device DPoP proof.',
        httpStatus: error.status,
        traceId: error.traceId,
        hop: 'relay',
        via: 'relay',
        failureCause: 'dpop_proof_rejected',
      })
    }
    if (
      error.status === 404 ||
      error.reason === 'not_linked' ||
      error.reason === 'environment_link_not_found' ||
      error.code === 'environment_link_not_found'
    ) {
      return new ConnectionBlockedError({
        reason: 'permission',
        detail: error.message,
        httpStatus: error.status,
        traceId: error.traceId,
        hop: 'relay',
        via: 'relay',
        failureCause: 'not_linked',
      })
    }
    if (error.status === 401 || error.status === 403) {
      return new ConnectionBlockedError({
        reason: 'authentication',
        detail: error.message,
        httpStatus: error.status,
        traceId: error.traceId,
        hop: 'relay',
        via: 'relay',
      })
    }
    if (error.status === 502 || error.status === 503 || error.status === 504) {
      const isTimeout =
        error.status === 504 ||
        error.endpointFailure === 'timeout' ||
        error.reason === 'timeout'
      const isOriginUnreachable =
        error.endpointFailure === 'origin_unreachable' ||
        error.offlineReason === 'origin_unreachable' ||
        error.reason === 'origin_unreachable'
      const cause = isTimeout
        ? 'timeout'
        : isOriginUnreachable
          ? 'origin_unreachable'
          : 'tunnel_down'
      return new ConnectionTransientError({
        reason: cause === 'timeout' ? 'timeout' : 'endpoint-unavailable',
        detail: error.message,
        httpStatus: error.status,
        traceId: error.traceId,
        hop: cause === 'origin_unreachable' ? 'server' : 'tunnel',
        via: 'relay',
        failureCause: cause,
      })
    }
    return new ConnectionTransientError({
      reason: 'relay-unavailable',
      detail: error.message,
      httpStatus: error.status,
      traceId: error.traceId,
      hop: 'relay',
      via: 'relay',
      failureCause: 'relay_error',
    })
  }
  return new ConnectionTransientError({
    reason: 'network',
    detail: error instanceof Error ? error.message : String(error),
    hop: 'relay',
    via: 'relay',
  })
}

export interface EnvironmentAuthorizationOptions {
  readonly vault: CredentialVault
  readonly getProofKey?: () => Promise<DpopProofKey>
  readonly authorizeCloud?: <T>(operation: (token: string) => Promise<T>) => Promise<T>
  readonly getCloudSession?: () => CloudSessionIdentity | null
  readonly connectPinnedTls?: (
    remoteHttpBaseUrl: string,
    tlsFingerprint: string,
  ) => Promise<DesktopPinnedTlsProxyInfo>
  readonly disconnectPinnedTls?: (proxyId: string) => Promise<void>
  readonly fetchImpl?: typeof fetch
  readonly now?: () => number
  readonly clientLabel?: string
  readonly clientDeviceType?: 'desktop' | 'mobile' | 'tablet' | 'unknown'
  readonly clientOs?: string
}

export class EnvironmentAuthorizationService {
  private readonly vault: CredentialVault
  private readonly getProofKey: () => Promise<DpopProofKey>
  private readonly authorizeCloud: EnvironmentAuthorizationOptions['authorizeCloud']
  private readonly getCloudSession: () => CloudSessionIdentity | null
  private readonly connectPinnedTls: (
    remoteHttpBaseUrl: string,
    tlsFingerprint: string,
  ) => Promise<DesktopPinnedTlsProxyInfo>
  private readonly disconnectPinnedTls: (proxyId: string) => Promise<void>
  private readonly hasCustomPinnedTlsConnector: boolean
  private readonly fetchImpl: typeof fetch
  private readonly now: () => number
  private clientLabel?: string
  private readonly clientDeviceType?: string
  private readonly clientOs?: string

  private readonly checkedDescriptors = new Map<
    string,
    { readonly descriptor: ExecutionEnvironmentDescriptor; readonly checkedAtMs: number }
  >()
  private readonly pinnedTlsProxies = new Map<string, DesktopPinnedTlsProxyInfo>()
  private readonly pinnedTlsConnectInFlight = new Map<string, Promise<DesktopPinnedTlsProxyInfo>>()
  private readonly directRenewalInFlight = new WeakMap<ConnectionCredential, Promise<Extract<ConnectionCredential, { kind: 'DpopCredential' }>>>()
  private readonly relayMintInFlight = new Map<EnvironmentId, {
    cloud: CloudSessionIdentity
    promise: Promise<{ token: StoredRelayDpopToken; descriptor: ExecutionEnvironmentDescriptor }>
  }>()

  constructor(options: EnvironmentAuthorizationOptions) {
    this.vault = options.vault
    this.getProofKey = options.getProofKey ?? loadOrCreateDpopProofKey
    this.authorizeCloud = options.authorizeCloud
    this.getCloudSession = options.getCloudSession ?? (() => null)
    this.hasCustomPinnedTlsConnector = Boolean(options.connectPinnedTls)
    this.connectPinnedTls = options.connectPinnedTls ?? desktopPinnedTlsApi.connect
    this.disconnectPinnedTls = options.disconnectPinnedTls ?? desktopPinnedTlsApi.disconnect
    this.fetchImpl = options.fetchImpl ?? ((input, init) => fetch(input, init))
    this.now = options.now ?? (() => Date.now())
    this.clientLabel = options.clientLabel
    this.clientDeviceType = options.clientDeviceType
    this.clientOs = options.clientOs
  }

  async resolvePinnedTlsProxy(
    remoteHttpBaseUrl: string,
    tlsFingerprint: string,
  ): Promise<DesktopPinnedTlsProxyInfo> {
    const normalizedFp = normalizeTlsFingerprint(tlsFingerprint)
    if (!normalizedFp) {
      throw new ConnectionBlockedError({
        reason: 'configuration',
        detail: 'Invalid TLS certificate fingerprint.',
        hop: 'device',
        via: 'direct',
      })
    }
    if (!this.hasCustomPinnedTlsConnector && !safeIsTauriRuntime()) {
      throw new ConnectionBlockedError({
        reason: 'configuration',
        detail: 'Pinned-TLS direct connections require the desktop app.',
        hop: 'device',
        via: 'direct',
      })
    }
    const canonicalRemote = normalizeBaseUrl(remoteHttpBaseUrl)
    const key = `${canonicalRemote}#${normalizedFp}`
    const cached = this.pinnedTlsProxies.get(key)
    if (cached) return cached
    const inFlight = this.pinnedTlsConnectInFlight.get(key)
    if (inFlight) return inFlight

    const run = (async () => {
      try {
        const info = await this.connectPinnedTls(canonicalRemote, normalizedFp)
        this.pinnedTlsProxies.set(key, info)
        return info
      } catch (err) {
        if (err instanceof ConnectionBlockedError || err instanceof ConnectionTransientError) {
          throw err
        }
        throw new ConnectionTransientError({
          reason: 'transport',
          detail: err instanceof Error ? err.message : String(err),
          hop: 'device',
          via: 'direct',
        })
      }
    })().finally(() => {
      if (this.pinnedTlsConnectInFlight.get(key) === run) {
        this.pinnedTlsConnectInFlight.delete(key)
      }
    })
    this.pinnedTlsConnectInFlight.set(key, run)
    return run
  }

  invalidatePinnedTlsProxy(
    remoteHttpBaseUrl: string,
    tlsFingerprint: string,
    failedProxyId?: string,
  ): void {
    const key = pinnedTlsProxyCacheKey(remoteHttpBaseUrl, tlsFingerprint)
    if (!key) return
    const cached = this.pinnedTlsProxies.get(key)
    if (cached) {
      if (failedProxyId && cached.proxyId !== failedProxyId) {
        void this.disconnectPinnedTls(failedProxyId).catch(() => {})
        return
      }
      this.pinnedTlsProxies.delete(key)
      void this.disconnectPinnedTls(cached.proxyId).catch(() => {})
    } else if (failedProxyId) {
      void this.disconnectPinnedTls(failedProxyId).catch(() => {})
    }
  }

  async releaseUnusedPinnedTlsProxies(activeKeys: ReadonlySet<string>): Promise<void> {
    const toDisconnect: string[] = []
    for (const [key, info] of this.pinnedTlsProxies) {
      if (!activeKeys.has(key)) {
        this.pinnedTlsProxies.delete(key)
        toDisconnect.push(info.proxyId)
      }
    }
    if (toDisconnect.length === 0) return
    await Promise.allSettled(
      toDisconnect.map((proxyId) => this.disconnectPinnedTls(proxyId).catch(() => {})),
    )
  }

  async releaseAllPinnedTlsProxies(): Promise<void> {
    await this.releaseUnusedPinnedTlsProxies(new Set())
  }

  setClientLabel(label: string): void {
    const trimmed = label.trim()
    if (trimmed) this.clientLabel = trimmed
  }

  /**
   * Remembers a public descriptor probe result for up to 5s ONLY when `keepsItsHost` is true
   * (HTTPS or loopback). Plain HTTP LAN addresses can belong to another machine after Wi-Fi changes
   * and are never cached across checks.
   */
  rememberCheckedDescriptor(
    httpBaseUrl: string,
    descriptor: ExecutionEnvironmentDescriptor | null,
    keepsItsHost: boolean,
    tlsFingerprint?: string,
  ): void {
    const key = descriptorCacheKey(httpBaseUrl, tlsFingerprint)
    if (!keepsItsHost || descriptor === null) {
      this.checkedDescriptors.delete(key)
      return
    }
    this.checkedDescriptors.set(key, {
      descriptor,
      checkedAtMs: this.now(),
    })
  }

  async verifyDirectEndpoint(input: {
    readonly expectedEnvironmentId: EnvironmentId
    readonly httpBaseUrl: string
    readonly transportHttpBaseUrl?: string
    readonly tlsFingerprint?: string
    readonly pinnedTlsProxyId?: string
    readonly timeoutMs?: number
    readonly signal?: AbortSignal
  }): Promise<ExecutionEnvironmentDescriptor> {
    const normalized = normalizeBaseUrl(input.httpBaseUrl)
    const transportBase = input.transportHttpBaseUrl
      ? normalizeBaseUrl(input.transportHttpBaseUrl)
      : normalized
    const key = descriptorCacheKey(normalized, input.tlsFingerprint)
    const cached = this.checkedDescriptors.get(key)
    this.checkedDescriptors.delete(key)

    let descriptor: ExecutionEnvironmentDescriptor
    if (
      cached &&
      cached.descriptor.environmentId === input.expectedEnvironmentId &&
      this.now() - cached.checkedAtMs <= CHECKED_DESCRIPTOR_TTL_MS
    ) {
      descriptor = cached.descriptor
    } else {
      try {
        descriptor = await fetchEnvironmentDescriptor({
          httpBaseUrl: transportBase,
          timeoutMs:
            input.timeoutMs ??
            (isNearbyUrl(normalized) ? NEARBY_DESCRIPTOR_TIMEOUT_MS : DEFAULT_HTTP_TIMEOUT_MS),
          fetchImpl: this.fetchImpl,
          signal: input.signal,
        })
      } catch (err) {
        if (input.tlsFingerprint && isLocalProxyTransportFailure(err, input.signal)) {
          this.invalidatePinnedTlsProxy(normalized, input.tlsFingerprint, input.pinnedTlsProxyId)
        }
        throw err
      }
    }

    if (descriptor.environmentId !== input.expectedEnvironmentId) {
      throw new ConnectionBlockedError({
        reason: 'configuration',
        detail: `Expected environment ${input.expectedEnvironmentId}, but host reported ${descriptor.environmentId}.`,
        hop: 'server',
        via: 'direct',
      })
    }
    return descriptor
  }

  /**
   * Exchanges a 5-minute pairing code (including `bindToSessionKey` codes minted over Kivio Link)
   * at `<httpBaseUrl>/oauth/token` using this device's ES256 DPoP proof key.
   */
  async exchangeDirectPairingCode(input: {
    readonly httpBaseUrl: string
    readonly pairingCode: string
    readonly tlsFingerprint?: string
    readonly clientLabel?: string
    readonly expectedEnvironmentId?: EnvironmentId
    readonly signal?: AbortSignal
  }): Promise<{
    readonly descriptor: ExecutionEnvironmentDescriptor
    readonly credential: Extract<ConnectionCredential, { kind: 'DpopCredential' }>
  }> {
    const canonicalBase = normalizeBaseUrl(input.httpBaseUrl)
    const tlsFingerprint = normalizeTlsFingerprint(input.tlsFingerprint)
    const proxy = tlsFingerprint
      ? await this.resolvePinnedTlsProxy(canonicalBase, tlsFingerprint)
      : null
    const transportBase = proxy ? normalizeBaseUrl(proxy.localHttpBaseUrl) : canonicalBase

    let descriptor: ExecutionEnvironmentDescriptor
    try {
      descriptor = await fetchEnvironmentDescriptor({
        httpBaseUrl: transportBase,
        timeoutMs: isNearbyUrl(canonicalBase) ? NEARBY_DESCRIPTOR_TIMEOUT_MS : DEFAULT_HTTP_TIMEOUT_MS,
        fetchImpl: this.fetchImpl,
        signal: input.signal,
      })
    } catch (err) {
      if (proxy && tlsFingerprint && isLocalProxyTransportFailure(err, input.signal)) {
        this.invalidatePinnedTlsProxy(canonicalBase, tlsFingerprint, proxy.proxyId)
      }
      throw err
    }
    if (
      input.expectedEnvironmentId &&
      descriptor.environmentId !== input.expectedEnvironmentId
    ) {
      throw new ConnectionBlockedError({
        reason: 'configuration',
        detail: `Expected environment ${input.expectedEnvironmentId}, got ${descriptor.environmentId}.`,
        hop: 'server',
        via: 'direct',
      })
    }

    const key = await this.getProofKey()
    const dpopTokenUrl = joinBaseUrlPath(canonicalBase, '/oauth/token')
    const fetchTokenUrl = joinBaseUrlPath(transportBase, '/oauth/token')
    const proof = await createDpopProof({
      method: 'POST',
      url: dpopTokenUrl,
      key,
      nowMs: this.now(),
    })

    const clientLabel = input.clientLabel?.trim() || this.clientLabel
    const requestedAtMs = this.now()
    let res: Response
    try {
      res = await fetchWithTimeout(
        fetchTokenUrl,
        {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            DPoP: proof,
            'X-Remote-Client': '1',
          },
          body: JSON.stringify({
            grant_type: OAUTH_TOKEN_EXCHANGE_GRANT,
            subject_token: input.pairingCode.trim(),
            subject_token_type: OAUTH_BOOTSTRAP_TOKEN_TYPE,
            requested_token_type: OAUTH_ACCESS_TOKEN_TYPE,
            ...(clientLabel ? { client_label: clientLabel } : {}),
            ...(this.clientDeviceType ? { client_device_type: this.clientDeviceType } : {}),
            ...(this.clientOs ? { client_os: this.clientOs } : {}),
          }),
          signal: input.signal,
        },
        DEFAULT_HTTP_TIMEOUT_MS,
        this.fetchImpl,
      )
    } catch (err) {
      if (proxy && tlsFingerprint && isLocalProxyTransportFailure(err, input.signal)) {
        this.invalidatePinnedTlsProxy(canonicalBase, tlsFingerprint, proxy.proxyId)
      }
      throw err
    }
    const raw: unknown = await res.json().catch(() => null)
    const body = isRecord(raw) ? raw : {}
    const serverTimeMs = parseServerTimeFromResponse(res, body)
    if (serverTimeMs !== undefined) {
      recordServerClock(descriptor.environmentId, {
        serverTimeMs,
        requestedAtMs,
        receivedAtMs: this.now(),
      })
    }
    if (!res.ok) {
      throw mapHostAuthHttpError(res.status, body, 'direct', descriptor.label, key.thumbprint)
    }
    const accessToken = typeof body.access_token === 'string' ? body.access_token : ''
    const expiresIn = typeof body.expires_in === 'number' ? body.expires_in : 3600
    if (!accessToken) {
      throw new ConnectionTransientError({
        reason: 'remote-unavailable',
        detail: 'Host did not return an access_token.',
        hop: 'server',
        via: 'direct',
        failureCause: 'invalid_response',
      })
    }
    return {
      descriptor,
      credential: {
        kind: 'DpopCredential',
        accessToken,
        expiresAtEpochMs: this.now() + expiresIn * 1000,
        dpopThumbprint: key.thumbprint,
      },
    }
  }

  /**
   * Ensures a direct DPoP session token is fresh (renewing in-place at `/oauth/token`
   * when within `DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS` = 60s of expiry).
   */
  async ensureFreshDirectDpopToken(
    connection: DirectDpopConnection,
    expectedEnvironmentId: EnvironmentId,
    rejectedAccessToken?: string,
  ): Promise<Extract<ConnectionCredential, { kind: 'DpopCredential' }>> {
    const stored = await this.vault.getDirect(connection.connectionId)
    if (!stored || stored.kind !== 'DpopCredential') {
      throw new ConnectionBlockedError({
        reason: 'authentication',
        detail: 'Missing saved credential for direct environment route.',
        hop: 'device',
        via: 'direct',
        failureCause: 'missing_credential',
      })
    }
    const now = this.now()
    if (
      stored.accessToken !== rejectedAccessToken &&
      stored.expiresAtEpochMs - DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS > now
    ) {
      return stored
    }
    const existingFlight = this.directRenewalInFlight.get(stored)
    if (existingFlight) return existingFlight

    const run = (async (): Promise<Extract<ConnectionCredential, { kind: 'DpopCredential' }>> => {
      const key = await this.getProofKey()
      const dpopTokenUrl = joinBaseUrlPath(
        connection.dpopHttpBaseUrl ?? connection.httpBaseUrl,
        '/oauth/token',
      )
      const fetchTokenUrl = joinBaseUrlPath(connection.httpBaseUrl, '/oauth/token')
      const proof = await createDpopProof({
        method: 'POST',
        url: dpopTokenUrl,
        accessToken: stored.accessToken,
        key,
        nowMs: now,
      })
      const requestedAtMs = this.now()
      let res: Response
      try {
        res = await fetchWithTimeout(
          fetchTokenUrl,
          {
            method: 'POST',
            headers: {
              'Content-Type': 'application/json',
              Authorization: `DPoP ${stored.accessToken}`,
              DPoP: proof,
              'X-Remote-Client': '1',
            },
            body: JSON.stringify({
              grant_type: OAUTH_DPOP_RENEWAL_GRANT,
              subject_token: stored.accessToken,
              subject_token_type: OAUTH_ACCESS_TOKEN_TYPE,
              requested_token_type: OAUTH_ACCESS_TOKEN_TYPE,
            }),
          },
          DEFAULT_HTTP_TIMEOUT_MS,
          this.fetchImpl,
        )
      } catch (err) {
        if (connection.tlsFingerprint && connection.dpopHttpBaseUrl && isLocalProxyTransportFailure(err)) {
          this.invalidatePinnedTlsProxy(
            connection.dpopHttpBaseUrl,
            connection.tlsFingerprint,
            connection.pinnedTlsProxyId,
          )
        }
        throw err
      }
      const raw: unknown = await res.json().catch(() => null)
      const body = isRecord(raw) ? raw : {}
      const serverTimeMs = parseServerTimeFromResponse(res, body)
      if (serverTimeMs !== undefined) {
        recordServerClock(expectedEnvironmentId, {
          serverTimeMs,
          requestedAtMs,
          receivedAtMs: this.now(),
        })
      }
      if (!res.ok) {
        throw mapHostAuthHttpError(res.status, body, 'direct', expectedEnvironmentId, key.thumbprint)
      }
      const accessToken = typeof body.access_token === 'string' ? body.access_token : ''
      const expiresIn = typeof body.expires_in === 'number' ? body.expires_in : 3600
      if (!accessToken) {
        throw new ConnectionTransientError({
          reason: 'remote-unavailable',
          detail: 'DPoP renewal response lacked access_token.',
          hop: 'server',
          via: 'direct',
        })
      }
      const renewed: Extract<ConnectionCredential, { kind: 'DpopCredential' }> = {
        kind: 'DpopCredential',
        accessToken,
        expiresAtEpochMs: this.now() + expiresIn * 1000,
        dpopThumbprint: key.thumbprint,
      }
      await this.vault.putDirect(connection.connectionId, renewed, stored)
      return renewed
    })()

    this.directRenewalInFlight.set(stored, run)
    try {
      return await run
    } finally {
      if (this.directRenewalInFlight.get(stored) === run) {
        this.directRenewalInFlight.delete(stored)
      }
    }
  }

  /**
   * Background renewal loop for a live socket: renews 60s before expiry so the host migrates
   * the live WebSocket session in-place without disconnecting.
   * For `cloud-connect` sessions (`directConnection` undefined), re-mints through Kivio Link
   * instead of self-renewing on the host!
   */
  async refreshDpopAuthorization(input: {
    readonly environmentId: EnvironmentId
    readonly directConnection?: DirectDpopConnection
    readonly rejectedAccessToken?: string
    readonly signal?: AbortSignal
  }): Promise<Extract<PreparedHttpAuthorization, { kind: 'Dpop' }>> {
    if (input.directConnection) {
      const renewed = await this.ensureFreshDirectDpopToken(
        input.directConnection,
        input.environmentId,
        input.rejectedAccessToken,
      )
      return {
        kind: 'Dpop',
        accessToken: renewed.accessToken,
        expiresAtEpochMs: renewed.expiresAtEpochMs,
        directConnection: input.directConnection,
      }
    }
    // Cloud-connect session: NEVER self-renew on host; re-request bootstrap from Kivio Link!
    const minted = await this.obtainOrReuseRelayToken({
      expectedEnvironmentId: input.environmentId,
      forceRefresh: true,
      signal: input.signal,
    })
    return {
      kind: 'Dpop',
      accessToken: minted.token.accessToken,
      expiresAtEpochMs: minted.token.expiresAtEpochMs,
    }
  }

  startPreExpiryRenewalLoop(input: {
    readonly environmentId: EnvironmentId
    readonly initialExpiresAtEpochMs: number
    readonly directConnection?: DirectDpopConnection
    readonly onRenewed?: (nextAuth: PreparedHttpAuthorization) => void
    readonly signal: AbortSignal
  }): void {
    let nextExpiry = input.initialExpiresAtEpochMs
    let timer: ReturnType<typeof setTimeout> | undefined

    const scheduleNext = () => {
      if (input.signal.aborted) return
      const delayMs = Math.max(1_000, nextExpiry - DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS - this.now())
      timer = setTimeout(() => {
        void (async () => {
          if (input.signal.aborted) return
          try {
            const renewed = await this.refreshDpopAuthorization({
              environmentId: input.environmentId,
              directConnection: input.directConnection,
              signal: input.signal,
            })
            if (input.signal.aborted) return
            nextExpiry = renewed.expiresAtEpochMs
            input.onRenewed?.(renewed)
            scheduleNext()
          } catch {
            // Retry in 15s if still before expiry and not aborted
            if (!input.signal.aborted) {
              timer = setTimeout(scheduleNext, 15_000)
            }
          }
        })()
      }, delayMs)
    }

    input.signal.addEventListener(
      'abort',
      () => {
        if (timer !== undefined) clearTimeout(timer)
      },
      { once: true },
    )
    scheduleNext()
  }

  private async issueDpopWebSocketUrl(input: {
    readonly environmentId: EnvironmentId
    readonly hostLabel: string
    readonly httpBaseUrl: string
    readonly wsBaseUrl: string
    readonly dpopHttpBaseUrl?: string
    readonly dpopWsBaseUrl?: string
    readonly tlsFingerprint?: string
    readonly pinnedTlsProxyId?: string
    readonly accessToken: string
    readonly via: 'relay' | 'direct'
    readonly timeoutMs?: number
    readonly signal?: AbortSignal
  }): Promise<string> {
    const key = await this.getProofKey()
    const ticketUrl = joinBaseUrlPath(input.httpBaseUrl, '/api/v1/auth/ws-ticket')
    const dpopTicketUrl = joinBaseUrlPath(
      input.dpopHttpBaseUrl ?? input.httpBaseUrl,
      '/api/v1/auth/ws-ticket',
    )
    const ticketProof = await createDpopProof({
      method: 'POST',
      url: dpopTicketUrl,
      accessToken: input.accessToken,
      key,
      nowMs: this.now(),
    })

    const requestedAtMs = this.now()
    let res: Response
    try {
      res = await fetchWithTimeout(
        ticketUrl,
        {
          method: 'POST',
          headers: {
            Authorization: `DPoP ${input.accessToken}`,
            DPoP: ticketProof,
            'X-Remote-Client': '1',
          },
          signal: input.signal,
        },
        input.timeoutMs ?? DEFAULT_HTTP_TIMEOUT_MS,
        this.fetchImpl,
      )
    } catch (cause) {
      if (input.tlsFingerprint && input.dpopHttpBaseUrl && !input.signal?.aborted) {
        this.invalidatePinnedTlsProxy(
          input.dpopHttpBaseUrl,
          input.tlsFingerprint,
          input.pinnedTlsProxyId,
        )
      }
      const isAbort = cause instanceof Error && cause.name === 'AbortError'
      throw new ConnectionTransientError({
        reason: isAbort ? 'timeout' : 'network',
        detail: isAbort ? 'WS ticket request timed out.' : 'Could not reach host for WS ticket.',
        hop: input.via === 'relay' ? 'tunnel' : 'server',
        via: input.via,
      })
    }

    const raw: unknown = await res.json().catch(() => null)
    const body = isRecord(raw) ? raw : {}
    const serverTimeMs = parseServerTimeFromResponse(res, body)
    if (serverTimeMs !== undefined) {
      recordServerClock(input.environmentId, {
        serverTimeMs,
        requestedAtMs,
        receivedAtMs: this.now(),
      })
    }
    if (!res.ok) {
      throw mapHostAuthHttpError(res.status, body, input.via, input.hostLabel, key.thumbprint)
    }

    const ticket = typeof body.ticket === 'string' ? body.ticket : ''
    if (!ticket) {
      throw new ConnectionTransientError({
        reason: 'remote-unavailable',
        detail: 'Host returned an empty WebSocket ticket.',
        hop: 'server',
        via: input.via,
      })
    }

    const wsUrlStr = joinBaseUrlPath(input.wsBaseUrl, '/ws/v1')
    const dpopWsUrlStr = joinBaseUrlPath(input.dpopWsBaseUrl ?? input.wsBaseUrl, '/ws/v1')
    const upgradeHttpUrl = toHttpOriginUrl(dpopWsUrlStr)
    const upgradeProof = await createDpopProof({
      method: 'GET',
      url: upgradeHttpUrl,
      accessToken: ticket,
      key,
      nowMs: this.now(),
    })

    const wsUrl = new URL(wsUrlStr)
    wsUrl.searchParams.set('ticket', ticket)
    wsUrl.searchParams.set('dpop', upgradeProof)
    wsUrl.searchParams.set('ackWindow', '16')
    wsUrl.searchParams.set('frameParts', '1')
    return wsUrl.toString()
  }

  async authorizeDesktop(input: {
    readonly expectedEnvironmentId: EnvironmentId
    readonly httpBaseUrl: string
    readonly wsBaseUrl?: string
    readonly authorization: Extract<PreparedHttpAuthorization, { kind: 'Bearer' | 'LocalDaemon' }>
    readonly signal?: AbortSignal
  }): Promise<AuthorizedEndpointResult> {
    const httpBaseUrl = normalizeBaseUrl(input.httpBaseUrl)
    const wsBaseUrl = input.wsBaseUrl
      ? normalizeBaseUrl(input.wsBaseUrl)
      : toWebSocketBaseUrl(httpBaseUrl)
    const descriptor = await this.verifyDirectEndpoint({
      expectedEnvironmentId: input.expectedEnvironmentId,
      httpBaseUrl,
      signal: input.signal,
    })

    const ticketUrl = joinBaseUrlPath(httpBaseUrl, '/api/v1/auth/ws-ticket')
    const res = await fetchWithTimeout(
      ticketUrl,
      {
        method: 'POST',
        headers: await this.buildAuthorizedHttpHeaders(ticketUrl, 'POST', input.authorization),
        redirect: 'error',
        signal: input.signal,
      },
      DEFAULT_HTTP_TIMEOUT_MS,
      this.fetchImpl,
    )
    const raw: unknown = await res.json().catch(() => null)
    const body = isRecord(raw) ? raw : {}
    if (!res.ok) {
      throw mapHostAuthHttpError(res.status, body, 'direct', descriptor.label, '')
    }
    const ticket = typeof body.ticket === 'string' ? body.ticket : ''
    const wsUrl = new URL(joinBaseUrlPath(wsBaseUrl, '/ws/v1'))
    wsUrl.searchParams.set('ticket', ticket)
    wsUrl.searchParams.set('ackWindow', '16')
    return {
      environmentId: descriptor.environmentId,
      label: descriptor.label,
      httpBaseUrl,
      socketUrl: wsUrl.toString(),
      descriptor,
      httpAuthorization: input.authorization,
    }
  }

  async authorizeDirectDpop(input: {
    readonly expectedEnvironmentId: EnvironmentId
    readonly connectionId: string
    readonly httpBaseUrl: string
    readonly wsBaseUrl?: string
    readonly tlsFingerprint?: string
    readonly signal?: AbortSignal
  }): Promise<AuthorizedEndpointResult> {
    const canonicalHttpBaseUrl = normalizeBaseUrl(input.httpBaseUrl)
    const canonicalWsBaseUrl = input.wsBaseUrl
      ? normalizeBaseUrl(input.wsBaseUrl)
      : toWebSocketBaseUrl(canonicalHttpBaseUrl)
    const tlsFingerprint = normalizeTlsFingerprint(input.tlsFingerprint)
    const proxy = tlsFingerprint
      ? await this.resolvePinnedTlsProxy(canonicalHttpBaseUrl, tlsFingerprint)
      : null
    const transportHttpBaseUrl = proxy
      ? normalizeBaseUrl(proxy.localHttpBaseUrl)
      : canonicalHttpBaseUrl
    const transportWsBaseUrl = proxy
      ? normalizeBaseUrl(proxy.localWsBaseUrl)
      : canonicalWsBaseUrl

    const descriptor = await this.verifyDirectEndpoint({
      expectedEnvironmentId: input.expectedEnvironmentId,
      httpBaseUrl: canonicalHttpBaseUrl,
      transportHttpBaseUrl,
      tlsFingerprint,
      pinnedTlsProxyId: proxy?.proxyId,
      signal: input.signal,
    })
    const directConnection: DirectDpopConnection = {
      connectionId: input.connectionId,
      httpBaseUrl: transportHttpBaseUrl,
      ...(tlsFingerprint && proxy
        ? {
            dpopHttpBaseUrl: canonicalHttpBaseUrl,
            tlsFingerprint,
            pinnedTlsProxyId: proxy.proxyId,
          }
        : {}),
    }
    let credential = await this.ensureFreshDirectDpopToken(
      directConnection,
      input.expectedEnvironmentId,
    )
    let socketUrl: string
    try {
      socketUrl = await this.issueDpopWebSocketUrl({
        environmentId: descriptor.environmentId,
        hostLabel: descriptor.label,
        httpBaseUrl: transportHttpBaseUrl,
        wsBaseUrl: transportWsBaseUrl,
        ...(tlsFingerprint && proxy
          ? {
              dpopHttpBaseUrl: canonicalHttpBaseUrl,
              dpopWsBaseUrl: canonicalWsBaseUrl,
              tlsFingerprint,
              pinnedTlsProxyId: proxy.proxyId,
            }
          : {}),
        accessToken: credential.accessToken,
        via: 'direct',
        signal: input.signal,
      })
    } catch (firstErr) {
      if (
        firstErr instanceof ConnectionBlockedError &&
        firstErr.reason === 'authentication' &&
        firstErr.failureCause !== 'session_revoked' &&
        firstErr.failureCause !== 'clock_skew' &&
        firstErr.failureCause !== 'dpop_proof_rejected'
      ) {
        credential = await this.ensureFreshDirectDpopToken(
          directConnection,
          input.expectedEnvironmentId,
          credential.accessToken,
        )
        socketUrl = await this.issueDpopWebSocketUrl({
          environmentId: descriptor.environmentId,
          hostLabel: descriptor.label,
          httpBaseUrl: transportHttpBaseUrl,
          wsBaseUrl: transportWsBaseUrl,
          ...(tlsFingerprint && proxy
            ? {
                dpopHttpBaseUrl: canonicalHttpBaseUrl,
                dpopWsBaseUrl: canonicalWsBaseUrl,
                tlsFingerprint,
                pinnedTlsProxyId: proxy.proxyId,
              }
            : {}),
          accessToken: credential.accessToken,
          via: 'direct',
          signal: input.signal,
        })
      } else {
        throw firstErr
      }
    }

    return {
      environmentId: descriptor.environmentId,
      label: descriptor.label,
      httpBaseUrl: transportHttpBaseUrl,
      ...(tlsFingerprint && proxy
        ? {
            dpopBaseUrl: canonicalHttpBaseUrl,
            tlsFingerprint,
            pinnedTlsProxyId: proxy.proxyId,
          }
        : {}),
      socketUrl,
      descriptor,
      httpAuthorization: {
        kind: 'Dpop',
        accessToken: credential.accessToken,
        expiresAtEpochMs: credential.expiresAtEpochMs,
        directConnection,
      },
    }
  }

  private assertCloudSession(expected: CloudSessionIdentity | null, signal?: AbortSignal): void {
    signal?.throwIfAborted()
    if (!expected || !sameCloudSession(expected, this.getCloudSession())) {
      throw new DOMException('Account changed', 'AbortError')
    }
  }

  private async obtainOrReuseRelayToken(input: {
    readonly expectedEnvironmentId: EnvironmentId
    readonly rejectedAccessToken?: string
    readonly forceRefresh?: boolean
    readonly signal?: AbortSignal
  }): Promise<{
    readonly token: StoredRelayDpopToken
    readonly descriptor?: ExecutionEnvironmentDescriptor
    readonly fromCache: boolean
  }> {
    const cloud = this.getCloudSession()
    if (!cloud || !cloud.accessToken) {
      throw new ConnectionTransientError({
        reason: 'session-pending',
        detail: 'Waiting for Kivio Link sign-in session.',
        hop: 'device',
        via: 'relay',
      })
    }
    const checkSession = () => this.assertCloudSession(cloud, input.signal)
    const key = await this.getProofKey()
    checkSession()
    const now = this.now()

    if (!input.forceRefresh) {
      const cached = await this.vault.getRelayToken(input.expectedEnvironmentId)
      checkSession()
      if (
        cached &&
        cached.environmentId === input.expectedEnvironmentId &&
        cached.accountId === cloud.accountId &&
        (cached.relayUrl ?? DEFAULT_KIVIO_LINK_PUBLIC_URL) === (cloud.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL) &&
        cached.dpopThumbprint === key.thumbprint &&
        cached.expiresAtEpochMs > now + DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS &&
        cached.accessToken !== input.rejectedAccessToken
      ) {
        return { token: cached, fromCache: true }
      }
    }

    if (input.rejectedAccessToken) {
      const cached = await this.vault.getRelayToken(input.expectedEnvironmentId)
      checkSession()
      if (cached?.accessToken === input.rejectedAccessToken) {
        await this.vault.removeRelayToken(input.expectedEnvironmentId, cached)
        checkSession()
      }
    }

    const inFlight = this.relayMintInFlight.get(input.expectedEnvironmentId)
    if (inFlight && sameCloudSession(inFlight.cloud, cloud)) {
      const minted = await inFlight.promise
      checkSession()
      return { ...minted, fromCache: false }
    }

    const mintPromise = (async () => {
      const relayBase = cloud.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
      const connectUrl = joinBaseUrlPath(
        relayBase,
        `/api/v1/environments/${encodeURIComponent(input.expectedEnvironmentId)}/connect`,
      )
      const connect = async (accessToken: string) => {
        checkSession()
        const dpopProof = await createDpopProof({
          method: 'POST', url: connectUrl, key, nowMs: this.now(),
        })
        checkSession()
        return kivioLinkCloudApi.connectEnvironment({
          relayUrl: relayBase,
          accessToken,
          environmentId: input.expectedEnvironmentId,
          dpopProof,
          clientProofKeyThumbprint: key.thumbprint,
        }, input.signal)
      }
      let bootstrap
      try {
        checkSession()
        bootstrap = this.authorizeCloud
          ? await this.authorizeCloud(connect)
          : await connect(cloud.accessToken)
      } catch (cloudErr) {
        throw mapRelayCloudError(cloudErr)
      }

      checkSession()
      if (bootstrap.environmentId !== input.expectedEnvironmentId) {
        throw new ConnectionBlockedError({
          reason: 'configuration',
          detail: `Kivio Link returned mismatched environmentId ${bootstrap.environmentId}.`,
          hop: 'relay',
          via: 'relay',
        })
      }

      const tunnelHttpBase = normalizeBaseUrl(bootstrap.endpoint.httpBaseUrl)
      const tunnelWsBase = bootstrap.endpoint.wsBaseUrl
        ? normalizeBaseUrl(bootstrap.endpoint.wsBaseUrl)
        : toWebSocketBaseUrl(tunnelHttpBase)

      const descriptor = await fetchEnvironmentDescriptor({
        httpBaseUrl: tunnelHttpBase,
        timeoutMs: DEFAULT_HTTP_TIMEOUT_MS,
        fetchImpl: this.fetchImpl,
        signal: input.signal,
      }).catch((err) => {
        if (err instanceof ConnectionTransientError) {
          throw new ConnectionTransientError({
            ...err,
            detail: err.detail,
            hop: 'tunnel',
            via: 'relay',
            failureCause: err.failureCause ?? 'tunnel_down',
          })
        }
        throw err
      })

      checkSession()
      if (descriptor.environmentId !== input.expectedEnvironmentId) {
        throw new ConnectionBlockedError({
          reason: 'configuration',
          detail: `Host behind tunnel reported environmentId ${descriptor.environmentId}.`,
          hop: 'server',
          via: 'relay',
        })
      }

      const tokenUrl = joinBaseUrlPath(tunnelHttpBase, '/oauth/token')
      const tokenProof = await createDpopProof({
        method: 'POST',
        url: tokenUrl,
        key,
        nowMs: this.now(),
      })
      const requestedAtMs = this.now()
      const res = await fetchWithTimeout(
        tokenUrl,
        {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            DPoP: tokenProof,
            'X-Remote-Client': '1',
          },
          body: JSON.stringify({
            grant_type: OAUTH_TOKEN_EXCHANGE_GRANT,
            subject_token: bootstrap.credential,
            subject_token_type: OAUTH_BOOTSTRAP_TOKEN_TYPE,
            requested_token_type: OAUTH_ACCESS_TOKEN_TYPE,
            ...(this.clientLabel ? { client_label: this.clientLabel } : {}),
            ...(this.clientDeviceType ? { client_device_type: this.clientDeviceType } : {}),
            ...(this.clientOs ? { client_os: this.clientOs } : {}),
          }),
          signal: input.signal,
        },
        DEFAULT_HTTP_TIMEOUT_MS,
        this.fetchImpl,
      )
      const raw: unknown = await res.json().catch(() => null)
      const body = isRecord(raw) ? raw : {}
      const serverTimeMs = parseServerTimeFromResponse(res, body)
      if (serverTimeMs !== undefined) {
        recordServerClock(descriptor.environmentId, {
          serverTimeMs,
          requestedAtMs,
          receivedAtMs: this.now(),
        })
      }
      if (!res.ok) {
        throw mapHostAuthHttpError(res.status, body, 'relay', descriptor.label, key.thumbprint)
      }

      const accessToken = typeof body.access_token === 'string' ? body.access_token : ''
      const expiresIn = typeof body.expires_in === 'number' ? body.expires_in : 3600
      if (!accessToken) {
        throw new ConnectionTransientError({
          reason: 'remote-unavailable',
          detail: 'Tunnel host did not issue an access token.',
          hop: 'server',
          via: 'relay',
        })
      }

      checkSession()
      const token: StoredRelayDpopToken = {
        environmentId: descriptor.environmentId,
        accountId: cloud.accountId,
        relayUrl: relayBase,
        label: descriptor.label,
        endpoint: {
          httpBaseUrl: tunnelHttpBase,
          wsBaseUrl: tunnelWsBase,
          providerKind: bootstrap.endpoint.providerKind,
        },
        accessToken,
        expiresAtEpochMs: this.now() + expiresIn * 1000,
        dpopThumbprint: key.thumbprint,
      }
      await this.vault.putRelayToken(token)
      return { token, descriptor }
    })()

    this.relayMintInFlight.set(input.expectedEnvironmentId, { cloud, promise: mintPromise })
    try {
      const minted = await mintPromise
      checkSession()
      return { ...minted, fromCache: false }
    } finally {
      if (this.relayMintInFlight.get(input.expectedEnvironmentId)?.promise === mintPromise) {
        this.relayMintInFlight.delete(input.expectedEnvironmentId)
      }
    }
  }

  /**
   * Authorizes an environment over `Kivio Link` (or over a direct LAN/Tailscale endpoint
   * borrowing the origin-independent DPoP access token minted via `Kivio Link`!).
   */
  async authorizeKivioLinkDpop(input: {
    readonly expectedEnvironmentId: EnvironmentId
    readonly directEndpoint?: {
      readonly httpBaseUrl: string
      readonly wsBaseUrl: string
      readonly tlsFingerprint?: string
    }
    readonly signal?: AbortSignal
  }): Promise<AuthorizedEndpointResult> {
    const via: 'relay' | 'direct' = input.directEndpoint ? 'direct' : 'relay'
    const owner = this.getCloudSession()
    const checkOwner = () => this.assertCloudSession(owner, input.signal)
    const canonicalDirectHttp = input.directEndpoint
      ? normalizeBaseUrl(input.directEndpoint.httpBaseUrl)
      : undefined
    const canonicalDirectWs = input.directEndpoint
      ? normalizeBaseUrl(input.directEndpoint.wsBaseUrl)
      : undefined
    const tlsFingerprint = input.directEndpoint
      ? normalizeTlsFingerprint(input.directEndpoint.tlsFingerprint)
      : undefined
    const proxy =
      canonicalDirectHttp && tlsFingerprint
        ? await this.resolvePinnedTlsProxy(canonicalDirectHttp, tlsFingerprint)
        : null
    const transportDirectHttp = proxy
      ? normalizeBaseUrl(proxy.localHttpBaseUrl)
      : canonicalDirectHttp
    const transportDirectWs = proxy
      ? normalizeBaseUrl(proxy.localWsBaseUrl)
      : canonicalDirectWs

    const directDescriptor =
      canonicalDirectHttp && transportDirectHttp
        ? await this.verifyDirectEndpoint({
            expectedEnvironmentId: input.expectedEnvironmentId,
            httpBaseUrl: canonicalDirectHttp,
            transportHttpBaseUrl: transportDirectHttp,
            tlsFingerprint,
            pinnedTlsProxyId: proxy?.proxyId,
            signal: input.signal,
          })
        : undefined

    if (owner) checkOwner()
    let selected = await this.obtainOrReuseRelayToken({
      expectedEnvironmentId: input.expectedEnvironmentId,
      signal: input.signal,
    })

    const tryOpen = async (
      token: StoredRelayDpopToken,
      knownDescriptor: ExecutionEnvironmentDescriptor | undefined,
      timeoutMs?: number,
    ): Promise<AuthorizedEndpointResult> => {
      checkOwner()
      const httpBaseUrl = normalizeBaseUrl(
        transportDirectHttp ?? token.endpoint.httpBaseUrl,
      )
      const wsBaseUrl = normalizeBaseUrl(
        transportDirectWs ?? token.endpoint.wsBaseUrl,
      )
      const descriptorPromise =
        knownDescriptor !== undefined
          ? Promise.resolve(knownDescriptor)
          : fetchEnvironmentDescriptor({
              httpBaseUrl: token.endpoint.httpBaseUrl,
              timeoutMs: timeoutMs ?? DEFAULT_HTTP_TIMEOUT_MS,
              fetchImpl: this.fetchImpl,
              signal: input.signal,
            })

      const [socketUrl, descriptor] = await Promise.all([
        this.issueDpopWebSocketUrl({
          environmentId: token.environmentId,
          hostLabel: token.label,
          httpBaseUrl,
          wsBaseUrl,
          ...(tlsFingerprint && proxy && canonicalDirectHttp && canonicalDirectWs
            ? {
                dpopHttpBaseUrl: canonicalDirectHttp,
                dpopWsBaseUrl: canonicalDirectWs,
                tlsFingerprint,
                pinnedTlsProxyId: proxy.proxyId,
              }
            : {}),
          accessToken: token.accessToken,
          via,
          timeoutMs,
          signal: input.signal,
        }),
        descriptorPromise,
      ])

      checkOwner()
      if (descriptor.environmentId !== input.expectedEnvironmentId) {
        throw new ConnectionBlockedError({
          reason: 'configuration',
          detail: `Environment mismatch: expected ${input.expectedEnvironmentId}, got ${descriptor.environmentId}.`,
          hop: 'server',
          via,
        })
      }

      return {
        environmentId: descriptor.environmentId,
        label: descriptor.label,
        httpBaseUrl,
        ...(tlsFingerprint && proxy && canonicalDirectHttp
          ? {
              dpopBaseUrl: canonicalDirectHttp,
              tlsFingerprint,
              pinnedTlsProxyId: proxy.proxyId,
            }
          : {}),
        socketUrl,
        descriptor,
        httpAuthorization: {
          kind: 'Dpop',
          accessToken: token.accessToken,
          expiresAtEpochMs: token.expiresAtEpochMs,
        },
      }
    }

    if (selected.fromCache) {
      try {
        return await tryOpen(
          selected.token,
          directDescriptor ?? selected.descriptor,
          CACHED_SOCKET_TICKET_TIMEOUT_MS,
        )
      } catch (cachedErr) {
        checkOwner()
        if (cachedErr instanceof ConnectionBlockedError && cachedErr.reason === 'configuration') {
          throw cachedErr
        }
        // Unreachable direct LAN address does not invalidate the Kivio Link token for the tunnel!
        if (
          input.directEndpoint &&
          cachedErr instanceof ConnectionTransientError &&
          cachedErr.reason !== 'approval-pending'
        ) {
          throw cachedErr
        }
        selected = await this.obtainOrReuseRelayToken({
          expectedEnvironmentId: input.expectedEnvironmentId,
          rejectedAccessToken: selected.token.accessToken,
          forceRefresh: true,
          signal: input.signal,
        })
      }
    }

    try {
      return await tryOpen(selected.token, directDescriptor ?? selected.descriptor)
    } catch (err) {
      checkOwner()
      if (!input.directEndpoint || err instanceof ConnectionBlockedError) {
        await this.vault.removeRelayToken(input.expectedEnvironmentId, selected.token)
      }
      throw err
    }
  }

  /**
   * Builds HTTP headers (including fresh URL-bound ES256 `DPoP` proof with `ath`) for any
   * authenticated request (`/api/v1/rpc`, `/api/v1/shell`, etc.) against a `PreparedConnection`.
   */
  async buildAuthorizedHttpHeaders(
    url: string,
    method: string,
    auth: PreparedHttpAuthorization,
  ): Promise<Record<string, string>> {
    switch (auth.kind) {
      case 'LocalDaemon':
        return {
          Authorization: await primaryLocalProof(method, url),
          'X-Remote-Client': '1',
        }
      case 'SameOriginCookie':
        return { 'X-Remote-Client': '1' }
      case 'Bearer':
        return {
          Authorization: `Bearer ${auth.token}`,
          'X-Remote-Client': '1',
        }
      case 'Dpop': {
        const key = await this.getProofKey()
        const proof = await createDpopProof({
          method,
          url,
          accessToken: auth.accessToken,
          key,
          nowMs: this.now(),
        })
        return {
          Authorization: `DPoP ${auth.accessToken}`,
          DPoP: proof,
          'X-Remote-Client': '1',
        }
      }
    }
  }
}
