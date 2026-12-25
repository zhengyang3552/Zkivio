import { invokeLocalHost as invoke, listen } from './environmentIpc'

// The host encodes even a void RPC result as JSON null. An HTTP 200 from a
// proxy or captive portal cannot establish that the requested action ran.
export class InvalidRpcResultError extends TypeError {}

export async function readRpcResult(response: Response): Promise<unknown> {
  const type = response.headers.get('content-type')?.split(';', 1)[0].trim().toLowerCase()
  if (type === 'application/octet-stream') return response.arrayBuffer()
  if (type === 'application/json') {
    try {
      return await response.json()
    } catch (error) {
      if (!(error instanceof SyntaxError)) throw error
    }
  }
  throw new InvalidRpcResultError('设备返回的操作结果无法识别。')
}

export function safeIsTauriRuntime(): boolean {
  if (typeof window === 'undefined') return false
  if (
    typeof document !== 'undefined' &&
    (document.documentElement?.dataset?.remoteWeb === '1' ||
      Boolean(document.querySelector?.('meta[name="kivio-remote-web"]')))
  ) {
    return false
  }
  return '__TAURI_INTERNALS__' in window
}

export const DEFAULT_KIVIO_LINK_PUBLIC_URL = 'https://link.kivio-desktop.xyz'

export type EnvironmentPlatformOs = 'darwin' | 'linux' | 'windows' | 'unknown'
export type EnvironmentPlatformArch = 'arm64' | 'x64' | 'other'
export type EnvironmentMachineKind =
  | 'server'
  | 'cloud'
  | 'linux'
  | 'desktop'
  | 'laptop'
  | 'mac-mini'
  | 'mac-studio'

export interface ExecutionEnvironmentPlatform {
  os: EnvironmentPlatformOs | string
  arch: EnvironmentPlatformArch | string
  machine?: EnvironmentMachineKind | string | null
}

const TLS_FINGERPRINT_RE = /^sha256:[0-9a-f]{64}$/i

export function normalizeTlsFingerprint(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined
  const trimmed = raw.trim()
  if (!TLS_FINGERPRINT_RE.test(trimmed)) return undefined
  return trimmed.toLowerCase()
}

export interface ReportedDirectEndpoint {
  httpBaseUrl: string
  wsBaseUrl?: string
  kind?: 'lan' | 'tailnet' | 'vpn' | 'public' | string
  tlsFingerprint?: string
}

export interface ExecutionEnvironmentCapabilities {
  repositoryIdentity?: boolean
  connectionProbe?: boolean
  accessTokenRenewal?: boolean
  sessionKeyPairing?: boolean
  attachmentUploads?: boolean
  previewTunnelSetting?: boolean
  peerLinks?: boolean
  mcpModeLimitHeader?: boolean
  commandStatusLookup?: boolean
  linkFence?: boolean
  linkThreadStream?: boolean
  linkClientPairing?: boolean
  linkPairingForLink?: boolean
  threadHandoff?: boolean
  threadImport?: boolean
  shellThreadFamilies?: boolean
  shellOlderSettled?: boolean
  wsAckWindow?: number
  hostPhysicalTools?: boolean
  [key: string]: unknown
}

export interface ExecutionEnvironmentDescriptor {
  environmentId: string
  label: string
  serverVersion: string
  protocolVersion?: number
  orchestrationProtocolVersion?: number
  dbMigration?: string | number | null
  databaseMigration?: string | number | null
  platform: ExecutionEnvironmentPlatform
  alwaysOn?: boolean | null
  directEndpoints?: ReportedDirectEndpoint[]
  capabilities: ExecutionEnvironmentCapabilities
}

export interface HostResourcesSnapshot {
  cpuCount: number
  cpuUtilization: number | null
  availableMemoryBytes: number
  totalMemoryBytes: number
  sampledAt: number
}

export interface PrimaryLocalBootstrapInfo {
  environmentId: string
  label: string
  httpBaseUrl: string
  wsBaseUrl: string
  reusedDaemon: boolean
  descriptor?: ExecutionEnvironmentDescriptor | null
}

export interface KivioLinkCloudUser {
  id: string
  userId?: string
  email: string
  displayName?: string | null
  avatarUrl?: string | null
  authProvider?: string | null
  emailVerified?: boolean
  createdAt?: string | number
}

export type KivioLinkOAuthProviderId = 'google' | 'github'

export interface KivioLinkOAuthProviderStatus {
  id: KivioLinkOAuthProviderId
  enabled: boolean
}

export interface KivioLinkRelayStatus {
  ok: boolean
  version?: string
  relayIssuer?: string
  passwordAuthEnabled?: boolean
  oauthProviders?: KivioLinkOAuthProviderStatus[]
}

export interface KivioLinkDeviceAuthorization {
  deviceCode: string
  userCode: string
  verificationUri: string
  verificationUriComplete: string
  expiresIn: number
  interval: number
}

export type KivioLinkDeviceTokenPollResult =
  | {
      status: 'pending'
      slowDown?: boolean
    }
  | {
      status: 'approved'
      accessToken: string
      tokenType: string
      expiresIn: number
      refreshToken?: string
      scope?: string
    }

export interface KivioLinkAuthResult {
  user: KivioLinkCloudUser
  accessToken: string
  refreshToken?: string
  tokenType?: string
  expiresAt?: string | number | null
}

export interface KivioLinkManagedEndpoint {
  httpBaseUrl: string
  wsBaseUrl: string
  providerKind?: string
}

export interface KivioLinkCloudEnvironment {
  environmentId: string
  label: string
  status: 'online' | 'offline'
  endpoint?: KivioLinkManagedEndpoint | null
  offlineReason?: 'tunnel_released' | string | null
  endpointFailure?: string | null
  endpointStatus?: number | null
  descriptor?: ExecutionEnvironmentDescriptor | null
  linkedAt?: string | number | null
  checkedAt?: string | number | null
  generation?: number
  holdWebhooksWhileOffline?: boolean
  notificationsEnabled?: boolean
}

export interface KivioLinkHostRequest {
  requestId: string
  id?: string
  status: 'pending' | 'approved' | 'rejected' | 'linked' | 'expired' | string
  environmentId: string
  environmentPublicKey?: string
  hostKeyThumbprint?: string
  verificationCode?: string
  label: string
  managedTunnelsEnabled?: boolean
  reported?: {
    hostName?: string
    platform?: string
    arch?: string
    version?: string
  } | null
  createdAt: string | number
  lastSeenAt?: string | number
  expiresAt: string | number
  decidedAt?: string | number | null
}

export interface KivioLinkConnectResult {
  environmentId: string
  endpoint: KivioLinkManagedEndpoint
  credential: string
  expiresAt: string | number
}

export interface KivioLinkActivityItem {
  environmentId: string
  threadId?: string
  projectTitle?: string | null
  threadTitle?: string | null
  phase?: string
  headline?: string | null
  detail?: string | null
  modelTitle?: string | null
  updatedAt?: string | number
  deepLink?: string | null
  title?: string
  status?: string
  summary?: string
}

export interface KivioLinkHostConfig {
  enabled: boolean
  userDisabled?: boolean
  relayUrl: string
  requireConnectDeviceApproval: boolean
  holdWebhooksWhileOffline?: boolean
  notificationsEnabled?: boolean
  customLabel?: string | null
}

export interface KivioLinkHostPendingDevice {
  proofKeyThumbprint: string
  thumbprint?: string
  verificationCode: string
  label?: string
  deviceType?: string
  os?: string
  requestedAt?: number | string
  expiresAt?: number | string
}

export interface KivioLinkHostApprovedDevice {
  proofKeyThumbprint: string
  thumbprint?: string
  verificationCode: string
  label?: string
  deviceType?: string
  os?: string
  approvedAt: number | string
  lastSeenAt?: number | string | null
}

export interface KivioLinkHostSnapshot {
  environmentId: string
  hostKeyThumbprint?: string
  label: string
  config: KivioLinkHostConfig
  linked: boolean
  linkedEmail?: string | null
  cloudUserId?: string | null
  tunnelConnected: boolean
  tunnelGeneration?: number
  tunnelEndpoint?: KivioLinkManagedEndpoint | null
  pendingHostRequest?: {
    requestId: string
    email?: string
    forEmail?: string
    verificationCode: string
    expiresAt: string | number
  } | null
  lastError?: string | null
  pendingDevices: KivioLinkHostPendingDevice[]
  approvedDevices: KivioLinkHostApprovedDevice[]
}

export interface DesktopSshEnvironmentTarget {
  alias: string
  hostname: string
  username?: string
  port?: number
  remoteKivioPath?: string
}

export interface DesktopSshEnvironmentLease {
  connectionId: string
  environmentId: string
  label: string
  target: DesktopSshEnvironmentTarget
  httpBaseUrl: string
  wsBaseUrl: string
  bearerToken?: string
  ownership: 'managed' | 'external'
}

export interface DesktopPreviewTunnelInfo {
  tunnelId: string
  environmentId: string
  environmentLabel?: string
  mode?: string
  localPort?: number
  remotePort: number
  localUrl?: string
  localSocksAddr: string
  localHttpProxyUrl?: string
  activeConnections: number
  createdAt: number
}

export interface TailscaleStatusInfo {
  installed: boolean
  running: boolean
  backendState?: string | null
  selfDnsName?: string | null
  tailscaleIps: string[]
  httpsUrl?: string | null
  serveActive: boolean
  serveCommand?: string | null
  detail?: string | null
}

export interface DiscoveredNearbyDevice {
  environmentId: string
  label: string
  source: 'lan' | 'tailscale' | 'lan+tailscale' | string
  httpBaseUrl: string
  alternateUrls?: string[]
  tailscaleHttpsUrl?: string | null
  tlsFingerprint?: string
  os?: string | null
  machine?: string | null
  version?: string | null
}

export interface DesktopPinnedTlsProxyInfo {
  proxyId: string
  remoteHttpBaseUrl: string
  tlsFingerprint: string
  localHttpBaseUrl: string
  localWsBaseUrl: string
}

export type KivioLinkDirectoryEvent =
  | {
      readonly type: 'connected'
      readonly seq: number
      readonly keepAliveSeconds?: number
    }
  | {
      readonly type: 'directory_changed'
      readonly seq: number
      readonly reason: string
      readonly environmentId?: string
      readonly status?: 'online' | 'offline' | null
      readonly generation?: number
      readonly timestamp?: string
    }

export const KIVIO_LINK_EVENTS_WATCHDOG_MS = 75_000

const MIN_RETRY_AFTER_MS = 1_000
const MAX_RETRY_AFTER_MS = 120_000

function clampRetryAfterMs(ms: number): number {
  return Math.max(MIN_RETRY_AFTER_MS, Math.min(MAX_RETRY_AFTER_MS, Math.round(ms)))
}

export class KivioLinkHttpError extends Error {
  readonly status: number
  readonly code?: string
  readonly reason?: string
  readonly dpopFailureReason?: string
  readonly endpointFailure?: string
  readonly offlineReason?: string
  readonly retryAfterSeconds?: number
  readonly retryAfterMs?: number
  readonly serverTimeMs?: number
  readonly verificationCode?: string
  readonly traceId?: string

  constructor(input: {
    status: number
    message: string
    code?: string
    reason?: string
    dpopFailureReason?: string
    endpointFailure?: string
    offlineReason?: string
    retryAfterSeconds?: number
    retryAfterMs?: number
    serverTimeMs?: number
    verificationCode?: string
    traceId?: string
  }) {
    super(input.message)
    this.name = 'KivioLinkHttpError'
    this.status = input.status
    this.code = input.code
    this.reason = input.reason
    this.dpopFailureReason = input.dpopFailureReason
    this.endpointFailure = input.endpointFailure
    this.offlineReason = input.offlineReason
    this.retryAfterSeconds = input.retryAfterSeconds
    this.retryAfterMs =
      input.retryAfterMs !== undefined &&
      Number.isFinite(input.retryAfterMs) &&
      input.retryAfterMs > 0
        ? clampRetryAfterMs(input.retryAfterMs)
        : input.retryAfterSeconds !== undefined &&
            Number.isFinite(input.retryAfterSeconds) &&
            input.retryAfterSeconds > 0
          ? clampRetryAfterMs(input.retryAfterSeconds * 1000)
          : undefined
    this.serverTimeMs = input.serverTimeMs
    this.verificationCode = input.verificationCode
    this.traceId = input.traceId
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function joinUrlPath(baseUrl: string, relativePath: string): string {
  const url = new URL(baseUrl)
  const basePath = url.pathname.replace(/\/+$/, '')
  const cleanRel = relativePath.startsWith('/') ? relativePath : `/${relativePath}`
  url.pathname = `${basePath}${cleanRel}` || '/'
  return url.toString()
}

function parseServerTimeHeader(response: Response): number | undefined {
  const headerVal =
    response.headers.get('x-kivio-server-time-ms') ??
    response.headers.get('X-Kivio-Server-Time-Ms')
  if (!headerVal) return undefined
  const parsed = Number(headerVal)
  return Number.isFinite(parsed) ? parsed : undefined
}

async function parseKivioLinkResponse(response: Response): Promise<unknown> {
  const headerServerTime = parseServerTimeHeader(response)
  const data: unknown = await response.json().catch(() => null)
  if (response.ok) return data

  const body = isRecord(data) ? data : {}
  const serverTimeMs =
    typeof body.serverTimeMs === 'number'
      ? body.serverTimeMs
      : typeof body.server_time_ms === 'number'
        ? body.server_time_ms
        : headerServerTime
  const dpopFailureReason =
    typeof body.dpopFailureReason === 'string'
      ? body.dpopFailureReason
      : typeof body.dpop_failure_reason === 'string'
        ? body.dpop_failure_reason
        : typeof body.failureReason === 'string'
          ? body.failureReason
          : undefined
  const code = typeof body.code === 'string' ? body.code : undefined
  const reason =
    typeof body.reason === 'string'
      ? body.reason
      : typeof body.error === 'string'
        ? body.error
        : undefined
  const verificationCode =
    typeof body.verificationCode === 'string'
      ? body.verificationCode
      : typeof body.verification_code === 'string'
        ? body.verification_code
        : undefined
  const endpointFailure =
    typeof body.endpointFailure === 'string'
      ? body.endpointFailure
      : typeof body.endpoint_failure === 'string'
        ? body.endpoint_failure
        : undefined
  const offlineReason =
    typeof body.offlineReason === 'string'
      ? body.offlineReason
      : typeof body.offline_reason === 'string'
        ? body.offline_reason
        : undefined
  const retryAfterHeader = response.headers.get('retry-after') ?? response.headers.get('Retry-After')
  const retryAfterTrimmed = retryAfterHeader?.trim() ?? ''
  const retryAfterParsed = retryAfterTrimmed ? Number(retryAfterTrimmed) : Number.NaN
  const retryAfterDateDeltaMs =
    !Number.isFinite(retryAfterParsed) && retryAfterTrimmed
      ? Date.parse(retryAfterTrimmed) - Date.now()
      : Number.NaN
  const retryAfterSeconds =
    Number.isFinite(retryAfterParsed) && retryAfterParsed > 0
      ? retryAfterParsed
      : typeof body.retryAfterSeconds === 'number' &&
          Number.isFinite(body.retryAfterSeconds) &&
          body.retryAfterSeconds > 0
        ? body.retryAfterSeconds
        : typeof body.retry_after === 'number' &&
            Number.isFinite(body.retry_after) &&
            body.retry_after > 0
          ? body.retry_after
          : undefined
  const retryAfterMs =
    retryAfterSeconds !== undefined
      ? clampRetryAfterMs(retryAfterSeconds * 1000)
      : Number.isFinite(retryAfterDateDeltaMs) && retryAfterDateDeltaMs > 0
        ? clampRetryAfterMs(retryAfterDateDeltaMs)
        : undefined
  const traceId =
    typeof body.traceId === 'string'
      ? body.traceId
      : typeof body.trace_id === 'string'
        ? body.trace_id
        : undefined
  const message =
    typeof body.message === 'string'
      ? body.message
      : typeof body.detail === 'string'
        ? body.detail
        : typeof body.error === 'string'
          ? body.error
          : `HTTP ${response.status}`

  throw new KivioLinkHttpError({
    status: response.status,
    message,
    code,
    reason,
    dpopFailureReason,
    endpointFailure,
    offlineReason,
    retryAfterSeconds,
    retryAfterMs,
    serverTimeMs,
    verificationCode,
    traceId,
  })
}

function normalizeCloudUser(raw: unknown): KivioLinkCloudUser {
  const record = isRecord(raw) ? raw : {}
  const id =
    typeof record.id === 'string' && record.id
      ? record.id
      : typeof record.userId === 'string'
        ? record.userId
        : ''
  return {
    id,
    userId: typeof record.userId === 'string' ? record.userId : id,
    email: typeof record.email === 'string' ? record.email : '',
    displayName: typeof record.displayName === 'string' ? record.displayName : null,
    ...(typeof record.avatarUrl === 'string' || record.avatarUrl === null
      ? { avatarUrl: record.avatarUrl }
      : {}),
    ...(typeof record.authProvider === 'string' || record.authProvider === null
      ? { authProvider: record.authProvider }
      : {}),
    emailVerified: typeof record.emailVerified === 'boolean' ? record.emailVerified : undefined,
    createdAt:
      typeof record.createdAt === 'string' || typeof record.createdAt === 'number'
        ? record.createdAt
        : undefined,
  }
}

export function buildKivioLinkOAuthStartUrl(input: {
  relayUrl?: string
  provider: KivioLinkOAuthProviderId
  userCode: string
  prompt?: 'select_account' | 'consent'
}): string {
  const base = (input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim().replace(/\/+$/, '')
  const params = new URLSearchParams({ user_code: input.userCode.trim() })
  if (input.prompt) params.set('prompt', input.prompt)
  return `${base}/api/v1/auth/${input.provider}/start?${params.toString()}`
}

function normalizeHostRequest(raw: unknown): KivioLinkHostRequest {
  const record = isRecord(raw) ? raw : {}
  const reported = isRecord(record.reported) ? record.reported : null
  const requestId =
    typeof record.requestId === 'string' && record.requestId
      ? record.requestId
      : typeof record.id === 'string'
        ? record.id
        : ''
  const label =
    typeof record.label === 'string' && record.label.trim()
      ? record.label
      : reported && typeof reported.hostName === 'string' && reported.hostName.trim()
        ? reported.hostName
        : typeof record.environmentId === 'string'
          ? record.environmentId
          : requestId
  return {
    requestId,
    id: requestId,
    status: typeof record.status === 'string' ? record.status : 'pending',
    environmentId: typeof record.environmentId === 'string' ? record.environmentId : '',
    environmentPublicKey:
      typeof record.environmentPublicKey === 'string' ? record.environmentPublicKey : undefined,
    hostKeyThumbprint:
      typeof record.hostKeyThumbprint === 'string' ? record.hostKeyThumbprint : undefined,
    verificationCode:
      typeof record.verificationCode === 'string' ? record.verificationCode : undefined,
    label,
    managedTunnelsEnabled:
      typeof record.managedTunnelsEnabled === 'boolean' ? record.managedTunnelsEnabled : undefined,
    reported: reported
      ? {
          hostName: typeof reported.hostName === 'string' ? reported.hostName : undefined,
          platform: typeof reported.platform === 'string' ? reported.platform : undefined,
          arch: typeof reported.arch === 'string' ? reported.arch : undefined,
          version: typeof reported.version === 'string' ? reported.version : undefined,
        }
      : null,
    createdAt:
      typeof record.createdAt === 'string' || typeof record.createdAt === 'number'
        ? record.createdAt
        : Date.now(),
    lastSeenAt:
      typeof record.lastSeenAt === 'string' || typeof record.lastSeenAt === 'number'
        ? record.lastSeenAt
        : undefined,
    expiresAt:
      typeof record.expiresAt === 'string' || typeof record.expiresAt === 'number'
        ? record.expiresAt
        : Date.now(),
    decidedAt:
      typeof record.decidedAt === 'string' || typeof record.decidedAt === 'number'
        ? record.decidedAt
        : null,
  }
}

function parseIssuedTokens(raw: unknown): Extract<KivioLinkDeviceTokenPollResult, { status: 'approved' }> {
  const record = isRecord(raw) ? raw : {}
  const accessToken =
    typeof record.access_token === 'string'
      ? record.access_token
      : typeof record.accessToken === 'string'
        ? record.accessToken
        : ''
  const tokenType =
    typeof record.token_type === 'string'
      ? record.token_type
      : typeof record.tokenType === 'string'
        ? record.tokenType
        : 'Bearer'
  const expiresIn =
    typeof record.expires_in === 'number'
      ? record.expires_in
      : typeof record.expiresIn === 'number'
        ? record.expiresIn
        : 3600
  const refreshToken =
    typeof record.refresh_token === 'string'
      ? record.refresh_token
      : typeof record.refreshToken === 'string'
        ? record.refreshToken
        : undefined
  const scope = typeof record.scope === 'string' ? record.scope : undefined
  return {
    status: 'approved',
    accessToken,
    tokenType,
    expiresIn,
    ...(refreshToken ? { refreshToken } : {}),
    ...(scope ? { scope } : {}),
  }
}

function parseAuthResult(raw: Record<string, unknown>): KivioLinkAuthResult {
  const accessToken =
    typeof raw.accessToken === 'string'
      ? raw.accessToken
      : typeof raw.access_token === 'string'
        ? raw.access_token
        : ''
  const refreshToken =
    typeof raw.refreshToken === 'string' && raw.refreshToken
      ? raw.refreshToken
      : typeof raw.refresh_token === 'string' && raw.refresh_token
        ? raw.refresh_token
        : undefined
  const tokenType =
    typeof raw.tokenType === 'string'
      ? raw.tokenType
      : typeof raw.token_type === 'string'
        ? raw.token_type
        : 'Bearer'
  const expiresIn =
    typeof raw.expiresIn === 'number' && Number.isFinite(raw.expiresIn)
      ? raw.expiresIn
      : typeof raw.expires_in === 'number' && Number.isFinite(raw.expires_in)
        ? raw.expires_in
        : undefined
  const expiresAt =
    typeof raw.expiresAt === 'string' || typeof raw.expiresAt === 'number'
      ? raw.expiresAt
      : expiresIn && expiresIn > 0
        ? new Date(Date.now() + expiresIn * 1000).toISOString()
        : null
  return {
    user: normalizeCloudUser(raw.user),
    accessToken,
    ...(refreshToken ? { refreshToken } : {}),
    tokenType,
    expiresAt,
  }
}

export const kivioLinkCloudApi = {
  async health(relayUrl = DEFAULT_KIVIO_LINK_PUBLIC_URL, signal?: AbortSignal) {
    const res = await fetch(joinUrlPath(relayUrl, '/api/v1/health'), {
      cache: 'no-store',
      signal,
    })
    return (await parseKivioLinkResponse(res)) as {
      ok: boolean
      version: string
      relayIssuer: string
      cloudMintPublicKey: string
    }
  },

  async status(
    relayUrl = DEFAULT_KIVIO_LINK_PUBLIC_URL,
    signal?: AbortSignal,
  ): Promise<KivioLinkRelayStatus> {
    const res = await fetch(joinUrlPath(relayUrl, '/api/v1/status'), {
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    const record = isRecord(raw) ? raw : {}
    const oauthProviders: KivioLinkOAuthProviderStatus[] | undefined = Array.isArray(
      record.oauthProviders,
    )
      ? record.oauthProviders
          .filter(isRecord)
          .filter(
            (item): item is Record<string, unknown> & { id: KivioLinkOAuthProviderId } =>
              (item.id === 'google' || item.id === 'github') && typeof item.enabled === 'boolean',
          )
          .map((item) => ({
            id: item.id,
            enabled: Boolean(item.enabled),
          }))
      : undefined
    return {
      ok: typeof record.ok === 'boolean' ? record.ok : true,
      ...(typeof record.version === 'string' ? { version: record.version } : {}),
      ...(typeof record.relayIssuer === 'string' ? { relayIssuer: record.relayIssuer } : {}),
      ...(typeof record.passwordAuthEnabled === 'boolean'
        ? { passwordAuthEnabled: record.passwordAuthEnabled }
        : {}),
      ...(oauthProviders !== undefined ? { oauthProviders } : {}),
    }
  },

  buildOAuthStartUrl: buildKivioLinkOAuthStartUrl,

  async startDeviceAuth(
    input?: { relayUrl?: string; clientId?: string; scope?: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkDeviceAuthorization> {
    const base = input?.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/oauth/device'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        client_id: input?.clientId ?? 'kivio-desktop',
        scope: input?.scope ?? 'environments:all',
      }),
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    const record = isRecord(raw) ? raw : {}
    const deviceCode =
      typeof record.device_code === 'string'
        ? record.device_code
        : typeof record.deviceCode === 'string'
          ? record.deviceCode
          : ''
    const userCode =
      typeof record.user_code === 'string'
        ? record.user_code
        : typeof record.userCode === 'string'
          ? record.userCode
          : ''
    const baseTrimmed = base.trim().replace(/\/+$/, '')
    const verificationUri =
      typeof record.verification_uri === 'string'
        ? record.verification_uri
        : typeof record.verificationUri === 'string'
          ? record.verificationUri
          : `${baseTrimmed}/device`
    const verificationUriComplete =
      typeof record.verification_uri_complete === 'string'
        ? record.verification_uri_complete
        : typeof record.verificationUriComplete === 'string'
          ? record.verificationUriComplete
          : `${verificationUri}?user_code=${encodeURIComponent(userCode)}`
    const expiresIn =
      typeof record.expires_in === 'number'
        ? record.expires_in
        : typeof record.expiresIn === 'number'
          ? record.expiresIn
          : 600
    const interval =
      typeof record.interval === 'number' && Number.isFinite(record.interval)
        ? record.interval
        : 4
    return {
      deviceCode,
      userCode,
      verificationUri,
      verificationUriComplete,
      expiresIn,
      interval,
    }
  },

  async pollDeviceToken(
    input: { relayUrl?: string; deviceCode: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkDeviceTokenPollResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/oauth/token'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        grant_type: 'urn:ietf:params:oauth:grant-type:device_code',
        device_code: input.deviceCode,
      }),
      signal,
    })
    try {
      const raw = await parseKivioLinkResponse(res)
      return parseIssuedTokens(raw)
    } catch (err) {
      if (err instanceof KivioLinkHttpError && err.status === 400) {
        const oauthCode = err.code ?? err.reason
        if (oauthCode === 'authorization_pending') {
          return { status: 'pending' }
        }
        if (oauthCode === 'slow_down') {
          return { status: 'pending', slowDown: true }
        }
      }
      throw err
    }
  },

  async refreshSession(input: { relayUrl: string; refreshToken: string }, signal?: AbortSignal) {
    const res = await fetch(joinUrlPath(input.relayUrl, '/oauth/token'), {
      method: 'POST',
      redirect: 'error',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ grant_type: 'refresh_token', refresh_token: input.refreshToken }),
      signal,
    })
    const issued = parseIssuedTokens(await parseKivioLinkResponse(res))
    if (!issued.accessToken || !issued.refreshToken || !Number.isFinite(issued.expiresIn) || issued.expiresIn <= 0) {
      throw new Error('Invalid Kivio Link renewal response')
    }
    return { accessToken: issued.accessToken, refreshToken: issued.refreshToken, expiresIn: issued.expiresIn }
  },

  async register(
    input: { relayUrl?: string; email: string; password: string; displayName?: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkAuthResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/register'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        email: input.email.trim(),
        password: input.password,
        ...(input.displayName?.trim() ? { displayName: input.displayName.trim() } : {}),
      }),
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return parseAuthResult(raw)
  },

  async login(
    input: { relayUrl?: string; email: string; password: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkAuthResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/login'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email: input.email.trim(), password: input.password }),
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return parseAuthResult(raw)
  },

  async me(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkCloudUser> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/me'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return normalizeCloudUser(raw.user ?? raw)
  },

  async listEnvironments(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkCloudEnvironment[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/environments'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    // Absence is authoritative only in a complete, valid list. A malformed
    // response must never turn a temporary discovery error into an unlink.
    const rows = Array.isArray(raw) ? raw : isRecord(raw) ? raw.environments : null
    if (!Array.isArray(rows) ||
      (isRecord(raw) && (raw.hasMore || raw.nextCursor || raw.partial || raw.ok === false)) ||
      rows.some(row => !isRecord(row) || typeof row.environmentId !== 'string' || !row.environmentId.trim()) ||
      new Set(rows.map(row => row.environmentId)).size !== rows.length) {
      throw new Error('Incomplete Kivio Link device list')
    }
    return rows as KivioLinkCloudEnvironment[]
  },

  async unlinkEnvironment(
    input: { relayUrl?: string; accessToken: string; environmentId: string },
    signal?: AbortSignal,
  ): Promise<void> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/environments/${encodeURIComponent(input.environmentId)}`),
      {
        method: 'DELETE',
        headers: { Authorization: `Bearer ${input.accessToken}` },
        signal,
      },
    )
    await parseKivioLinkResponse(res)
  },

  async updateEnvironmentPreferences(
    input: {
      relayUrl?: string
      accessToken: string
      environmentId: string
      holdWebhooksWhileOffline?: boolean
      notificationsEnabled?: boolean
      label?: string
    },
    signal?: AbortSignal,
  ) {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(
        base,
        `/api/v1/environments/${encodeURIComponent(input.environmentId)}/preferences`,
      ),
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${input.accessToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          ...(input.holdWebhooksWhileOffline !== undefined
            ? { holdWebhooksWhileOffline: input.holdWebhooksWhileOffline }
            : {}),
          ...(input.notificationsEnabled !== undefined
            ? { notificationsEnabled: input.notificationsEnabled }
            : {}),
          ...(input.label !== undefined ? { label: input.label } : {}),
        }),
        signal,
      },
    )
    return parseKivioLinkResponse(res)
  },

  async listHostRequests(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkHostRequest[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/host-requests'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    const items = Array.isArray(raw)
      ? raw
      : isRecord(raw) && Array.isArray(raw.requests)
        ? raw.requests
        : []
    return items.map(normalizeHostRequest)
  },

  async approveHostRequest(
    input: {
      relayUrl?: string
      accessToken: string
      requestId: string
      hostKeyThumbprint?: string
    },
    signal?: AbortSignal,
  ): Promise<KivioLinkHostRequest> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/host-requests/${encodeURIComponent(input.requestId)}/approve`),
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${input.accessToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify(
          input.hostKeyThumbprint ? { hostKeyThumbprint: input.hostKeyThumbprint } : {},
        ),
        signal,
      },
    )
    return normalizeHostRequest(await parseKivioLinkResponse(res))
  },

  async rejectHostRequest(
    input: { relayUrl?: string; accessToken: string; requestId: string },
    signal?: AbortSignal,
  ): Promise<void> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/host-requests/${encodeURIComponent(input.requestId)}/reject`),
      {
        method: 'POST',
        headers: { Authorization: `Bearer ${input.accessToken}` },
        signal,
      },
    )
    await parseKivioLinkResponse(res)
  },

  async connectEnvironment(
    input: {
      relayUrl?: string
      accessToken: string
      environmentId: string
      dpopProof: string
      clientProofKeyThumbprint: string
      deviceId?: string
    },
    signal?: AbortSignal,
  ): Promise<KivioLinkConnectResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const url = joinUrlPath(
      base,
      `/api/v1/environments/${encodeURIComponent(input.environmentId)}/connect`,
    )
    const res = await fetch(url, {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${input.accessToken}`,
        DPoP: input.dpopProof,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        clientProofKeyThumbprint: input.clientProofKeyThumbprint,
        ...(input.deviceId ? { deviceId: input.deviceId } : {}),
      }),
      signal,
    })
    return (await parseKivioLinkResponse(res)) as KivioLinkConnectResult
  },

  async listActivity(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkActivityItem[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/activity'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    if (isRecord(raw)) {
      if (Array.isArray(raw.activities)) return raw.activities as KivioLinkActivityItem[]
      if (Array.isArray(raw.items)) return raw.items as KivioLinkActivityItem[]
    }
    return []
  },

  async watchEnvironmentEvents(
    input: {
      readonly relayUrl?: string
      readonly accessToken: string
      readonly onEvent: (event: KivioLinkDirectoryEvent) => void
      readonly watchdogTimeoutMs?: number
    },
    signal?: AbortSignal,
  ): Promise<void> {
    if (signal?.aborted) {
      throw new DOMException('Aborted', 'AbortError')
    }
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const watchdogMs = input.watchdogTimeoutMs ?? KIVIO_LINK_EVENTS_WATCHDOG_MS
    const streamAbort = new AbortController()
    let timedOut = false
    let watchdogTimer: ReturnType<typeof setTimeout> | null = null

    let reader: ReadableStreamDefaultReader<Uint8Array> | null = null
    const clearWatchdog = () => {
      if (watchdogTimer !== null) {
        clearTimeout(watchdogTimer)
        watchdogTimer = null
      }
    }
    const resetWatchdog = () => {
      clearWatchdog()
      if (watchdogMs > 0 && Number.isFinite(watchdogMs)) {
        watchdogTimer = setTimeout(() => {
          watchdogTimer = null
          timedOut = true
          streamAbort.abort()
          void reader?.cancel().catch(() => {})
        }, watchdogMs)
      }
    }
    const onCallerAbort = () => {
      streamAbort.abort()
      void reader?.cancel().catch(() => {})
    }
    signal?.addEventListener('abort', onCallerAbort, { once: true })

    try {
      resetWatchdog()
      const res = await fetch(joinUrlPath(base, '/api/v1/environments/events'), {
        method: 'GET',
        headers: {
          Authorization: `Bearer ${input.accessToken}`,
          Accept: 'text/event-stream',
        },
        cache: 'no-store',
        signal: streamAbort.signal,
      })
      resetWatchdog()
      if (!res.ok) {
        await parseKivioLinkResponse(res)
        return
      }
      const contentType = (res.headers.get('content-type') ?? '').toLowerCase()
      if (!contentType.includes('text/event-stream')) {
        await res.body?.cancel().catch(() => {})
        throw new KivioLinkHttpError({
          status: 404,
          code: 'unsupported_event_stream',
          message: 'Directory SSE endpoint returned non-event-stream content-type',
        })
      }
      if (!res.body) {
        throw new Error('Kivio Link event stream response lacked a body')
      }

      reader = res.body.getReader()
      const decoder = new TextDecoder('utf-8')
      let buffer = ''

      for (;;) {
        const { value, done } = await reader.read()
        if (streamAbort.signal.aborted) {
          if (timedOut && !signal?.aborted) {
            throw new Error('Kivio Link event stream timed out waiting for activity')
          }
          throw new DOMException('Aborted', 'AbortError')
        }
        resetWatchdog()
        if (done) {
          buffer += decoder.decode()
          const finalText = buffer.replace(/\r\n?/g, '\n')
          for (const block of finalText.split('\n\n')) {
            dispatchDirectorySseBlock(block, input.onEvent)
          }
          break
        }
        buffer += decoder.decode(value, { stream: true })
        const normalized = buffer.replace(/\r\n/g, '\n')
        let pendingCr = ''
        let work = normalized
        if (work.endsWith('\r')) {
          pendingCr = '\r'
          work = work.slice(0, -1)
        }
        work = work.replace(/\r/g, '\n')
        const blocks = work.split('\n\n')
        buffer = (blocks.pop() ?? '') + pendingCr
        for (const block of blocks) {
          dispatchDirectorySseBlock(block, input.onEvent)
        }
      }
    } catch (error) {
      if (timedOut && !signal?.aborted) {
        throw new Error('Kivio Link event stream timed out waiting for activity')
      }
      throw error
    } finally {
      clearWatchdog()
      signal?.removeEventListener('abort', onCallerAbort)
      if (reader) {
        await reader.cancel().catch(() => {})
      }
    }
  },
}

function dispatchDirectorySseBlock(
  block: string,
  onEvent: (event: KivioLinkDirectoryEvent) => void,
): void {
  if (!block) return
  let eventName = ''
  const dataLines: string[] = []
  for (const line of block.split('\n')) {
    if (!line || line.startsWith(':')) continue
    const colon = line.indexOf(':')
    const field = colon === -1 ? line : line.slice(0, colon)
    let value = colon === -1 ? '' : line.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    if (field === 'event') {
      eventName = value.trim()
    } else if (field === 'data') {
      dataLines.push(value)
    }
  }
  if (dataLines.length === 0) return
  let parsed: unknown
  try {
    parsed = JSON.parse(dataLines.join('\n'))
  } catch {
    return
  }
  if (!isRecord(parsed)) return
  const type = typeof parsed.type === 'string' ? parsed.type : eventName
  if (type === 'connected') {
    onEvent({
      type: 'connected',
      seq: typeof parsed.seq === 'number' && Number.isFinite(parsed.seq) ? parsed.seq : 0,
      ...(typeof parsed.keepAliveSeconds === 'number' && Number.isFinite(parsed.keepAliveSeconds)
        ? { keepAliveSeconds: parsed.keepAliveSeconds }
        : {}),
    })
  } else if (type === 'directory_changed') {
    onEvent({
      type: 'directory_changed',
      seq: typeof parsed.seq === 'number' && Number.isFinite(parsed.seq) ? parsed.seq : 0,
      reason: typeof parsed.reason === 'string' ? parsed.reason : 'unknown',
      ...(typeof parsed.environmentId === 'string' ? { environmentId: parsed.environmentId } : {}),
      ...(parsed.status === 'online' || parsed.status === 'offline' || parsed.status === null
        ? { status: parsed.status }
        : {}),
      ...(typeof parsed.generation === 'number' && Number.isFinite(parsed.generation)
        ? { generation: parsed.generation }
        : {}),
      ...(typeof parsed.timestamp === 'string' ? { timestamp: parsed.timestamp } : {}),
    })
  }
}

const LOCAL_FALLBACK_PREFIX = 'kivio:client-store:'

export function browserClientStoreKey(name: DesktopClientStoreKey): string {
  return LOCAL_FALLBACK_PREFIX + name
}

export class ClientStorageError extends Error {
  constructor() {
    super('Browser storage for Kivio is unavailable')
  }
}

/**
 * Desktop Private Client Store (`app_data_dir()/kivio_link/client_<key>.json`, 0700/0600 atomic JSON).
 * Only standalone Web/PWA uses browser storage. Desktop IPC failures must propagate
 * so a transient failure cannot load a stale catalog or create a second identity.
 */
export type DesktopClientStoreKey =
  | 'catalog'
  | 'credentials'
  | 'dpop_key'
  | 'cloud_session'
  | 'load_balancing'

export async function clientPrivateStoreRead(key: DesktopClientStoreKey): Promise<string | null> {
  if (safeIsTauriRuntime()) {
    return invoke<string | null>('kivio_client_store_read', { key })
  }
  try {
    if (typeof localStorage === 'undefined' && typeof window === 'undefined') return null
    return localStorage.getItem(browserClientStoreKey(key))
  } catch {
    if (key === 'load_balancing') return null
    throw new ClientStorageError()
  }
}

export async function clientPrivateStoreWrite(
  key: DesktopClientStoreKey,
  value: string | null,
): Promise<void> {
  if (safeIsTauriRuntime()) {
    return invoke<void>('kivio_client_store_write', { key, value })
  }
  try {
    if (typeof localStorage === 'undefined' && typeof window === 'undefined') return
    if (value === null) localStorage.removeItem(browserClientStoreKey(key))
    else localStorage.setItem(browserClientStoreKey(key), value)
  } catch {
    if (key !== 'load_balancing') throw new ClientStorageError()
  }
}

export class LocalHostVersionError extends Error {
  constructor() {
    super('本机服务版本不兼容，请更新并重启 Kivio 和本机服务。 / Update and restart Kivio and the local service.')
  }
}

export async function getPrimaryLocalBootstrap(): Promise<PrimaryLocalBootstrapInfo> {
  if (!safeIsTauriRuntime()) throw new Error('Local host discovery requires the desktop app.')
  const info = await invoke<PrimaryLocalBootstrapInfo>('kivio_primary_local_info')
  // A failed lookup must never silently promote a daemon client to an embedded host.
  if (
    !info || typeof info.environmentId !== 'string' || !info.environmentId.trim() ||
    typeof info.reusedDaemon !== 'boolean' || 'bearerToken' in info
  ) {
    throw new LocalHostVersionError()
  }
  return info
}

/** Single-use, method- and path-bound proof. Never store this response in a snapshot or vault. */
export async function primaryLocalProof(method: string, url: string): Promise<string> {
  if (!safeIsTauriRuntime()) throw new Error('Local daemon access requires the desktop app.')
  const endpoint = new URL(url)
  endpoint.search = ''
  endpoint.hash = ''
  return invoke<string>('kivio_primary_local_proof', { method, url: endpoint.toString() })
}

function isHostSnapshotPayload(value: unknown): value is Record<string, unknown> {
  if (!isRecord(value)) return false
  return (
    typeof value.environmentId === 'string' &&
    (isRecord(value.config) ||
      typeof value.enabled === 'boolean' ||
      typeof value.tunnelConnected === 'boolean')
  )
}

export function normalizeKivioLinkHostSnapshot(raw: unknown): KivioLinkHostSnapshot {
  const rec = isRecord(raw) ? raw : {}
  const cfg = isRecord(rec.config) ? rec.config : {}
  const enabled =
    typeof cfg.enabled === 'boolean'
      ? cfg.enabled
      : typeof rec.enabled === 'boolean'
        ? rec.enabled
        : false
  const userDisabled =
    typeof cfg.userDisabled === 'boolean'
      ? cfg.userDisabled
      : typeof rec.userDisabled === 'boolean'
        ? rec.userDisabled
        : false
  const relayUrl =
    typeof cfg.relayUrl === 'string' && cfg.relayUrl
      ? cfg.relayUrl
      : typeof rec.relayUrl === 'string' && rec.relayUrl
        ? rec.relayUrl
        : DEFAULT_KIVIO_LINK_PUBLIC_URL
  const requireConnectDeviceApproval =
    typeof cfg.requireConnectDeviceApproval === 'boolean'
      ? cfg.requireConnectDeviceApproval
      : typeof rec.requireConnectDeviceApproval === 'boolean'
        ? rec.requireConnectDeviceApproval
        : false
  const holdWebhooksWhileOffline =
    typeof cfg.holdWebhooksWhileOffline === 'boolean'
      ? cfg.holdWebhooksWhileOffline
      : typeof rec.holdWebhooksWhileOffline === 'boolean'
        ? rec.holdWebhooksWhileOffline
        : undefined
  const notificationsEnabled =
    typeof cfg.notificationsEnabled === 'boolean'
      ? cfg.notificationsEnabled
      : typeof rec.notificationsEnabled === 'boolean'
        ? rec.notificationsEnabled
        : undefined
  const rawCustomLabel =
    typeof cfg.customLabel === 'string'
      ? cfg.customLabel
      : typeof rec.customLabel === 'string'
        ? rec.customLabel
        : null
  const customLabel = rawCustomLabel && rawCustomLabel.trim() ? rawCustomLabel.trim() : null

  const rawPending = Array.isArray(rec.pendingDevices)
    ? rec.pendingDevices
    : Array.isArray(rec.pendingDeviceApprovals)
      ? rec.pendingDeviceApprovals
      : []
  const pendingDevices: KivioLinkHostPendingDevice[] = rawPending
    .filter(isRecord)
    .map((item) => {
      const thumbprint =
        typeof item.proofKeyThumbprint === 'string'
          ? item.proofKeyThumbprint
          : typeof item.thumbprint === 'string'
            ? item.thumbprint
            : ''
      return {
        proofKeyThumbprint: thumbprint,
        thumbprint,
        verificationCode:
          typeof item.verificationCode === 'string' ? item.verificationCode : '',
        ...(typeof item.label === 'string' ? { label: item.label } : {}),
        ...(typeof item.deviceType === 'string' ? { deviceType: item.deviceType } : {}),
        ...(typeof item.os === 'string' ? { os: item.os } : {}),
        ...(typeof item.requestedAt === 'number' || typeof item.requestedAt === 'string'
          ? { requestedAt: item.requestedAt }
          : {}),
        ...(typeof item.expiresAt === 'number' || typeof item.expiresAt === 'string'
          ? { expiresAt: item.expiresAt }
          : {}),
      }
    })

  const rawApproved = Array.isArray(rec.approvedDevices) ? rec.approvedDevices : []
  const approvedDevices: KivioLinkHostApprovedDevice[] = rawApproved
    .filter(isRecord)
    .map((item) => {
      const thumbprint =
        typeof item.proofKeyThumbprint === 'string'
          ? item.proofKeyThumbprint
          : typeof item.thumbprint === 'string'
            ? item.thumbprint
            : ''
      return {
        proofKeyThumbprint: thumbprint,
        thumbprint,
        verificationCode:
          typeof item.verificationCode === 'string' ? item.verificationCode : '',
        ...(typeof item.label === 'string' ? { label: item.label } : {}),
        ...(typeof item.deviceType === 'string' ? { deviceType: item.deviceType } : {}),
        ...(typeof item.os === 'string' ? { os: item.os } : {}),
        approvedAt:
          typeof item.approvedAt === 'number' || typeof item.approvedAt === 'string'
            ? item.approvedAt
            : 0,
        ...(typeof item.lastSeenAt === 'number' ||
        typeof item.lastSeenAt === 'string' ||
        item.lastSeenAt === null
          ? { lastSeenAt: item.lastSeenAt }
          : {}),
      }
    })

  const endpointRaw = isRecord(rec.tunnelEndpoint)
    ? rec.tunnelEndpoint
    : isRecord(rec.endpoint)
      ? rec.endpoint
      : null
  const tunnelEndpoint: KivioLinkManagedEndpoint | null =
    endpointRaw && typeof endpointRaw.httpBaseUrl === 'string'
      ? {
          httpBaseUrl: endpointRaw.httpBaseUrl,
          wsBaseUrl:
            typeof endpointRaw.wsBaseUrl === 'string'
              ? endpointRaw.wsBaseUrl
              : endpointRaw.httpBaseUrl.replace(/^http/i, 'ws'),
        }
      : null

  const pendingReqRaw = isRecord(rec.pendingHostRequest) ? rec.pendingHostRequest : null
  const pendingHostRequest =
    pendingReqRaw && typeof pendingReqRaw.requestId === 'string'
      ? {
          requestId: pendingReqRaw.requestId,
          email:
            typeof pendingReqRaw.email === 'string'
              ? pendingReqRaw.email
              : typeof pendingReqRaw.forEmail === 'string'
                ? pendingReqRaw.forEmail
                : '',
          verificationCode:
            typeof pendingReqRaw.verificationCode === 'string'
              ? pendingReqRaw.verificationCode
              : '',
          expiresAt:
            typeof pendingReqRaw.expiresAt === 'string' ||
            typeof pendingReqRaw.expiresAt === 'number'
              ? pendingReqRaw.expiresAt
              : 0,
        }
      : null

  const environmentId = typeof rec.environmentId === 'string' ? rec.environmentId : ''
  return {
    environmentId,
    ...(typeof rec.hostKeyThumbprint === 'string'
      ? { hostKeyThumbprint: rec.hostKeyThumbprint }
      : {}),
    label: typeof rec.label === 'string' && rec.label ? rec.label : environmentId,
    config: {
      enabled,
      userDisabled,
      relayUrl,
      requireConnectDeviceApproval,
      ...(holdWebhooksWhileOffline !== undefined ? { holdWebhooksWhileOffline } : {}),
      ...(notificationsEnabled !== undefined ? { notificationsEnabled } : {}),
      customLabel,
    },
    linked: Boolean(rec.linked),
    linkedEmail:
      typeof rec.linkedEmail === 'string'
        ? rec.linkedEmail
        : typeof rec.cloudUserEmail === 'string'
          ? rec.cloudUserEmail
          : null,
    cloudUserId: typeof rec.cloudUserId === 'string' ? rec.cloudUserId : null,
    tunnelConnected: Boolean(rec.tunnelConnected),
    ...(typeof rec.tunnelGeneration === 'number'
      ? { tunnelGeneration: rec.tunnelGeneration }
      : {}),
    tunnelEndpoint,
    pendingHostRequest,
    lastError: typeof rec.lastError === 'string' ? rec.lastError : null,
    pendingDevices,
    approvedDevices,
  }
}

export function normalizeDesktopPreviewTunnelInfo(raw: unknown): DesktopPreviewTunnelInfo {
  const rec = isRecord(raw) ? raw : {}
  const localPort = typeof rec.localPort === 'number' ? rec.localPort : undefined
  const localUrl = typeof rec.localUrl === 'string' ? rec.localUrl : undefined
  const localSocksAddr =
    typeof rec.localSocksAddr === 'string' && rec.localSocksAddr
      ? rec.localSocksAddr
      : localUrl && localUrl.length > 0
        ? localUrl
        : localPort !== undefined
          ? `127.0.0.1:${localPort}`
          : ''
  return {
    tunnelId: typeof rec.tunnelId === 'string' ? rec.tunnelId : '',
    environmentId: typeof rec.environmentId === 'string' ? rec.environmentId : '',
    ...(typeof rec.environmentLabel === 'string'
      ? { environmentLabel: rec.environmentLabel }
      : {}),
    ...(typeof rec.mode === 'string' ? { mode: rec.mode } : {}),
    ...(localPort !== undefined ? { localPort } : {}),
    remotePort: typeof rec.remotePort === 'number' ? rec.remotePort : 0,
    ...(localUrl !== undefined ? { localUrl } : {}),
    localSocksAddr,
    ...(typeof rec.localHttpProxyUrl === 'string'
      ? { localHttpProxyUrl: rec.localHttpProxyUrl }
      : {}),
    activeConnections: typeof rec.activeConnections === 'number' ? rec.activeConnections : 0,
    createdAt: typeof rec.createdAt === 'number' ? rec.createdAt : Date.now(),
  }
}

export type KivioLinkHostUpdateInput = Partial<KivioLinkHostConfig> & {
  label?: string | null
  cloudToken?: string | null
  cloudEmail?: string | null
  forEmail?: string | null
  expectedCloudUserId?: string | null
  unlink?: boolean
}

export const hostKivioLinkApi = {
  snapshot: async (): Promise<KivioLinkHostSnapshot> =>
    normalizeKivioLinkHostSnapshot(await invoke<unknown>('kivio_link_host_snapshot')),
  update: async (patch: KivioLinkHostUpdateInput): Promise<KivioLinkHostSnapshot> => {
    let raw: unknown
    try {
      raw = await invoke<unknown>('kivio_link_host_update', { config: patch, ...patch })
    } catch (err) {
      if (err instanceof KivioLinkHttpError) throw err
      const message = err instanceof Error ? err.message : String(err)
      if (/\(401\b|status[:= ]+401|invalid_bearer|auth_invalid/i.test(message)) {
        throw new KivioLinkHttpError({ status: 401, code: 'auth_invalid', message })
      }
      throw err
    }
    return isHostSnapshotPayload(raw)
      ? normalizeKivioLinkHostSnapshot(raw)
      : hostKivioLinkApi.snapshot()
  },
  approveDevice: async (thumbprintOrCode: string): Promise<KivioLinkHostSnapshot> => {
    const raw = await invoke<unknown>('kivio_link_approve_device', { thumbprintOrCode })
    return isHostSnapshotPayload(raw)
      ? normalizeKivioLinkHostSnapshot(raw)
      : hostKivioLinkApi.snapshot()
  },
  revokeDevice: async (thumbprint: string): Promise<KivioLinkHostSnapshot> => {
    const raw = await invoke<unknown>('kivio_link_revoke_device', { thumbprint })
    return isHostSnapshotPayload(raw)
      ? normalizeKivioLinkHostSnapshot(raw)
      : hostKivioLinkApi.snapshot()
  },
  subscribeChanged: async (
    handler: (snapshot: KivioLinkHostSnapshot) => void,
  ): Promise<() => void> => {
    if (!safeIsTauriRuntime()) return () => {}
    let unsubscribed = false
    let lastSerialized = ''
    const deliver = (snap: KivioLinkHostSnapshot) => {
      if (unsubscribed) return
      const serialized = JSON.stringify(snap)
      if (serialized === lastSerialized) return
      lastSerialized = serialized
      handler(snap)
    }
    const onPayload = (payload: unknown) => {
      if (unsubscribed) return
      if (isHostSnapshotPayload(payload)) {
        deliver(normalizeKivioLinkHostSnapshot(payload))
      } else {
        void hostKivioLinkApi
          .snapshot()
          .then(deliver)
          .catch(() => {})
      }
    }
    const results = await Promise.allSettled([
      listen<unknown>('kivio-link-host-changed', ({ payload }) => onPayload(payload)),
      listen<unknown>('kivio-link-changed', ({ payload }) => onPayload(payload)),
    ])
    const rejected = results.find(
      (result): result is PromiseRejectedResult => result.status === 'rejected',
    )
    if (rejected) {
      for (const result of results) {
        if (result.status === 'fulfilled') {
          try {
            result.value()
          } catch {
            // Best-effort cleanup of partially registered listener.
          }
        }
      }
      throw rejected.reason
    }
    const unlisteners = results.map(
      (result) => (result as PromiseFulfilledResult<() => void>).value,
    )
    return () => {
      unsubscribed = true
      for (const unlisten of unlisteners) {
        try {
          void Promise.resolve(unlisten()).catch(() => {})
        } catch {
          // Best-effort cleanup if Tauri event internals are unavailable during teardown.
        }
      }
    }
  },
}

export const desktopSshEnvironmentApi = {
  list: async (): Promise<DesktopSshEnvironmentLease[]> => {
    if (!safeIsTauriRuntime()) return []
    try {
      return await invoke<DesktopSshEnvironmentLease[]>('kivio_ssh_environments_list')
    } catch {
      return []
    }
  },
  connect: (target: DesktopSshEnvironmentTarget) =>
    invoke<DesktopSshEnvironmentLease>('kivio_ssh_environment_connect', { target }),
  disconnect: (connectionId: string) =>
    invoke<void>('kivio_ssh_environment_disconnect', { connectionId }),
}

export interface OpenPreviewTunnelInput {
  environmentId: string
  remotePort: number
  localPort?: number
  mode?: 'socks5' | 'tcp' | string
  previewWsUrl?: string
  bearerToken?: string
  dpopToken?: string
}

export const desktopPreviewTunnelApi = {
  list: async (): Promise<DesktopPreviewTunnelInfo[]> => {
    if (!safeIsTauriRuntime()) return []
    try {
      const raw = await invoke<unknown[]>('kivio_preview_tunnels_list')
      return Array.isArray(raw) ? raw.map(normalizeDesktopPreviewTunnelInfo) : []
    } catch {
      return []
    }
  },
  open: async (input: OpenPreviewTunnelInput): Promise<DesktopPreviewTunnelInfo> => {
    const raw = await invoke<unknown>('kivio_preview_tunnel_open', {
      ...input,
      input,
    })
    return normalizeDesktopPreviewTunnelInfo(raw)
  },
  close: (tunnelId: string) => invoke<void>('kivio_preview_tunnel_close', { tunnelId }),
}

export const desktopDirectDiscoveryApi = {
  tailscaleStatus: async (): Promise<TailscaleStatusInfo | null> => {
    if (!safeIsTauriRuntime()) return null
    try {
      return await invoke<TailscaleStatusInfo>('kivio_tailscale_status')
    } catch {
      return null
    }
  },
  setTailscaleServe: (enabled: boolean) =>
    invoke<TailscaleStatusInfo>('kivio_tailscale_serve_set', { enabled }),
  discoverNearby: async (): Promise<DiscoveredNearbyDevice[]> => {
    if (!safeIsTauriRuntime()) return []
    try {
      const list = await invoke<DiscoveredNearbyDevice[]>('kivio_discover_nearby_devices')
      return Array.isArray(list) ? list : []
    } catch {
      return []
    }
  },
}

export const desktopPinnedTlsApi = {
  connect: async (
    remoteHttpBaseUrl: string,
    tlsFingerprint: string,
  ): Promise<DesktopPinnedTlsProxyInfo> => {
    if (!safeIsTauriRuntime()) {
      throw new Error('Pinned-TLS direct connections require the desktop app.')
    }
    const normalized = normalizeTlsFingerprint(tlsFingerprint)
    if (!normalized) {
      throw new Error('Invalid TLS certificate fingerprint.')
    }
    return invoke<DesktopPinnedTlsProxyInfo>('kivio_pinned_tls_connect', {
      remoteHttpBaseUrl,
      tlsFingerprint: normalized,
    })
  },
  disconnect: async (proxyId: string): Promise<void> => {
    if (!safeIsTauriRuntime() || !proxyId) return
    await invoke<void>('kivio_pinned_tls_disconnect', { proxyId })
  },
}

export async function fetchHostResourcesViaRpc(
  invokeFn: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> = (cmd, args) =>
    invoke(cmd, args),
): Promise<HostResourcesSnapshot | null> {
  try {
    const raw = await invokeFn('host_resources_snapshot')
    if (!isRecord(raw)) return null
    return {
      cpuCount: typeof raw.cpuCount === 'number' ? raw.cpuCount : 0,
      cpuUtilization: typeof raw.cpuUtilization === 'number' ? raw.cpuUtilization : null,
      availableMemoryBytes:
        typeof raw.availableMemoryBytes === 'number' ? raw.availableMemoryBytes : 0,
      totalMemoryBytes: typeof raw.totalMemoryBytes === 'number' ? raw.totalMemoryBytes : 0,
      sampledAt: typeof raw.sampledAt === 'number' ? raw.sampledAt : Date.now(),
    }
  } catch {
    return null
  }
}

/** A write may have reached its host. Never turn this into a new send. */
export class UnconfirmedCommandError extends Error {
  readonly name = 'UnconfirmedCommandError'
  constructor(message = '提交结果待确认，请在原设备核对后再操作。') {
    super(message)
  }
}

export type RemotePolicyErrorCode =
  | 'local_only'
  | 'local_admin_only'
  | 'requires_full_device'
  | 'policy_denied'

export type RemoteCommandTier =
  | 'local_physical_only'
  | 'local_admin_only'
  | 'owner_full_device'
  | 'session_basic'

export type RemoteSessionTier =
  | 'local_admin'
  | 'owner_full_device'
  | 'session_basic'
  | 'scoped'

export interface RemotePolicyErrorInfo {
  readonly code: RemotePolicyErrorCode
  readonly requiredTier?: RemoteCommandTier
  readonly rawMessage?: string
}

const REMOTE_POLICY_ERROR_CODES = new Set<string>([
  'local_only',
  'local_admin_only',
  'requires_full_device',
  'policy_denied',
])

const REMOTE_COMMAND_TIERS = new Set<string>([
  'local_physical_only',
  'local_admin_only',
  'owner_full_device',
  'session_basic',
])

const REMOTE_SESSION_TIERS = new Set<string>([
  'local_admin',
  'owner_full_device',
  'session_basic',
  'scoped',
])

const GENERIC_POLICY_DENIED_MESSAGES = new Set([
  'forbidden',
  'unavailable',
  'this operation is unavailable in remote web',
])

export function isRemotePolicyErrorCode(value: unknown): value is RemotePolicyErrorCode {
  return typeof value === 'string' && REMOTE_POLICY_ERROR_CODES.has(value)
}

export function isRemoteCommandTier(value: unknown): value is RemoteCommandTier {
  return typeof value === 'string' && REMOTE_COMMAND_TIERS.has(value)
}

export function isRemoteSessionTier(value: unknown): value is RemoteSessionTier {
  return typeof value === 'string' && REMOTE_SESSION_TIERS.has(value)
}

/**
 * Parses the structured 403 JSON envelope from `/api/v1/rpc`.
 * Returns `null` for legacy unstructured `{ ok: false, error: '...' }` responses.
 */
export function parseRemotePolicyError(payload: unknown): RemotePolicyErrorInfo | null {
  if (!isRecord(payload) || !isRemotePolicyErrorCode(payload.code)) return null
  const rawTier = payload.requiredTier ?? payload.required_tier
  const requiredTier = isRemoteCommandTier(rawTier) ? rawTier : undefined
  const rawMessage =
    typeof payload.message === 'string' && payload.message.trim()
      ? payload.message.trim()
      : typeof payload.error === 'string' && payload.error.trim()
        ? payload.error.trim()
        : undefined
  return {
    code: payload.code,
    ...(requiredTier ? { requiredTier } : {}),
    ...(rawMessage ? { rawMessage } : {}),
  }
}

export function formatRemotePolicyError(
  info: RemotePolicyErrorInfo,
  options?: { readonly lang?: 'zh' | 'en' },
): string {
  const en = options?.lang === 'en'
  switch (info.code) {
    case 'local_only':
      return en
        ? 'This feature is only available in the local desktop window and cannot run in a remote session.'
        : '此功能为本机桌面窗口专属能力，无法在远程会话中执行。'
    case 'local_admin_only':
      return en
        ? 'This host administration action can only be run from the local desktop app or host CLI.'
        : '此宿主机管理操作仅限在宿主机本机管理端或 CLI 中执行。'
    case 'requires_full_device':
      return en
        ? 'The current restricted or LAN Cookie session cannot perform privileged host development or configuration actions. Pair this device with full access over HTTPS / Tailscale HTTPS (ES256 DPoP) or Kivio Link and try again.'
        : '当前为受限或局域网 Cookie 会话，无法执行此宿主机开发或配置操作。请改用 HTTPS / Tailscale HTTPS（ES256 DPoP 配对）或 Kivio Link 完成全权设备配对后再试。'
    case 'policy_denied': {
      const reason = info.rawMessage?.trim()
      const hasSpecificReason =
        Boolean(reason) && !GENERIC_POLICY_DENIED_MESSAGES.has(reason!.toLowerCase())
      if (en) {
        return hasSpecificReason
          ? `Blocked by host security policy: ${reason}`
          : 'Blocked by host security policy.'
      }
      return hasSpecificReason
        ? `宿主机安全策略拒绝了该路径或操作：${reason}`
        : '宿主机安全策略拒绝了该路径或操作。'
    }
  }
}

export class RemoteHttpError extends Error {
  readonly code?: RemotePolicyErrorCode
  readonly requiredTier?: RemoteCommandTier
  readonly rawMessage?: string

  constructor(
    readonly status: number,
    readonly detail?: unknown,
    policy?: RemotePolicyErrorInfo | null,
  ) {
    super(
      policy
        ? formatRemotePolicyError(policy)
        : typeof detail === 'string'
          ? detail
          : `Remote Web HTTP ${status}`,
    )
    this.name = 'RemoteHttpError'
    if (policy) {
      this.code = policy.code
      this.requiredTier = policy.requiredTier
      this.rawMessage = policy.rawMessage
    }
  }
}

export function extractRemotePolicyError(error: unknown): RemotePolicyErrorInfo | null {
  if (error instanceof RemoteHttpError && error.code) {
    return {
      code: error.code,
      ...(error.requiredTier ? { requiredTier: error.requiredTier } : {}),
      ...(error.rawMessage ? { rawMessage: error.rawMessage } : {}),
    }
  }
  if (!isRecord(error) || !isRemotePolicyErrorCode(error.code)) return null
  const requiredTier = isRemoteCommandTier(error.requiredTier) ? error.requiredTier : undefined
  const rawMessage =
    typeof error.rawMessage === 'string' && error.rawMessage.trim()
      ? error.rawMessage.trim()
      : typeof error.message === 'string' && error.message.trim()
        ? error.message.trim()
        : undefined
  return {
    code: error.code,
    ...(requiredTier ? { requiredTier } : {}),
    ...(rawMessage ? { rawMessage } : {}),
  }
}
