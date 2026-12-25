// @vitest-environment jsdom
import { createMemoryCredentialVault } from './clientStore'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { clientPrivateStoreRead, clientPrivateStoreWrite, getPrimaryLocalBootstrap } from '../api/environmentContracts'
import {
  buildKivioLinkOAuthStartUrl,
  ClientStorageError,
  kivioLinkCloudApi,
  KivioLinkHttpError,
  normalizeTlsFingerprint,
} from '../api/environmentContracts'
import { createConnectionDriver } from './driver'
import type { WebSocketLike } from './session'
import {
  EnvironmentAuthorizationService,
  OAUTH_DPOP_RENEWAL_GRANT,
  OAUTH_TOKEN_EXCHANGE_GRANT,
} from './authorization'
import { EnvironmentRegistry } from './registry'
import { getServerClockOffset, resetServerClocksForTest } from './clock'
import {
  computeDpopJwkThumbprint,
  connectDeviceVerificationCode,
  consumeWindowPairingFragment,
  createDpopProof,
  loadOrCreateDpopProofKey,
  normalizeDpopHtu,
  parsePairingInput,
  resetDpopKeyCacheForTest,
} from './dpop'
import { ConnectionBlockedError, ConnectionTransientError } from './model'

function decodeJwtPart(segment: string): Record<string, unknown> {
  const padded = segment.replace(/-/g, '+').replace(/_/g, '/')
  const json = atob(padded + '='.repeat((4 - (padded.length % 4)) % 4))
  return JSON.parse(json) as Record<string, unknown>
}

describe('ES256 DPoP Crypto, Pairing Fragment Wipe & Authorization Service', () => {
  beforeEach(() => {
    resetDpopKeyCacheForTest()
    resetServerClocksForTest()
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  })

  it('never falls back to browser storage on desktop private-store failures', async () => {
    const invoke = vi.fn().mockRejectedValue(new Error('desktop unavailable'))
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
    const store = { getItem: vi.fn(() => 'stale'), setItem: vi.fn() }
    vi.stubGlobal('localStorage', store)
    await expect(clientPrivateStoreRead('credentials')).rejects.toThrow('desktop unavailable')
    await expect(clientPrivateStoreWrite('cloud_session', 'stub')).rejects.toThrow('desktop unavailable')
    await expect(loadOrCreateDpopProofKey()).rejects.toThrow('desktop unavailable')
    expect(store.getItem).not.toHaveBeenCalled()
    expect(store.setItem).not.toHaveBeenCalled()
    invoke.mockResolvedValueOnce(null).mockResolvedValueOnce(undefined)
    await expect(loadOrCreateDpopProofKey()).resolves.toHaveProperty('thumbprint')
  })

  it('propagates browser storage failures without including values in errors', async () => {
    const fail = () => { throw new DOMException('private value', 'QuotaExceededError') }
    vi.stubGlobal('localStorage', { getItem: fail, setItem: fail, removeItem: fail })
    await expect(clientPrivateStoreRead('credentials')).rejects.toBeInstanceOf(ClientStorageError)
    await expect(clientPrivateStoreWrite('credentials', 'private value')).rejects.toBeInstanceOf(ClientStorageError)
    await expect(clientPrivateStoreWrite('catalog', null)).rejects.toThrow('Browser storage for Kivio is unavailable')
  })

  it('rejects incomplete device responses instead of treating them as confirmed unlinks', async () => {
    const options = { accessToken: 'test', relayUrl: 'https://relay.example.org' }
    for (const value of [{}, { environments: [{}] }, { environments: [], hasMore: true }]) {
      vi.stubGlobal('fetch', vi.fn(async () => Response.json(value)))
      await expect(kivioLinkCloudApi.listEnvironments(options)).rejects.toThrow('Incomplete')
    }
    vi.stubGlobal('fetch', vi.fn(async () => Response.json({ environments: [] })))
    await expect(kivioLinkCloudApi.listEnvironments(options)).resolves.toEqual([])
  })

  it('does not turn failed or legacy daemon discovery into an embedded host', async () => {
    const invoke = vi.fn()
      .mockRejectedValueOnce(new Error('Host unavailable'))
      .mockResolvedValueOnce({ environmentId: 'owner', reusedDaemon: true, bearerToken: 'legacy' })
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
    await expect(getPrimaryLocalBootstrap()).rejects.toThrow('Host unavailable')
    await expect(getPrimaryLocalBootstrap()).rejects.toThrow('版本不兼容')
  })

  it('uses one-use desktop IPC proofs for daemon reconnects and HTTP without storing them', async () => {
    const base = 'http://127.0.0.1:3773'
    let issued = 0
    const invoke = vi.fn(async () => `KivioLocal proof-${++issued}`)
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
    const headers: Array<string | null> = []
    const auth = new EnvironmentAuthorizationService({
      vault: createMemoryCredentialVault(),
      fetchImpl: async (input, init) => {
        if (String(input).endsWith('/descriptor')) {
          return Response.json({
            environmentId: 'daemon-a',
            label: 'Host',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            capabilities: {},
          })
        }
        headers.push(new Headers(init?.headers).get('Authorization'))
        return Response.json({ ticket: `ws-${issued}` })
      },
    })
    const local = {
      expectedEnvironmentId: 'daemon-a',
      httpBaseUrl: base,
      authorization: { kind: 'LocalDaemon' as const },
    }
    const first = await auth.authorizeDesktop(local)
    const second = await auth.authorizeDesktop(local)
    expect(headers).toEqual(['KivioLocal proof-1', 'KivioLocal proof-2'])
    expect(first.socketUrl).not.toBe(second.socketUrl)
    expect(second.httpAuthorization).toEqual({ kind: 'LocalDaemon' })
    expect(JSON.stringify(second)).not.toContain('proof-')
    const next = await auth.buildAuthorizedHttpHeaders(
      `${base}/api/v1/shell?resumeFrom=2`,
      'GET',
      second.httpAuthorization,
    )
    expect(next.Authorization).toBe('KivioLocal proof-3')
    expect(invoke).toHaveBeenLastCalledWith('kivio_primary_local_proof', {
      method: 'GET',
      url: `${base}/api/v1/shell`,
    }, undefined)
    invoke.mockRejectedValueOnce(new Error('daemon stopped'))
    await expect(auth.authorizeDesktop(local)).rejects.toThrow('daemon stopped')
    expect(headers).toHaveLength(2)
  })

  it('generates P-256 DPoP keypair, RFC 7638 thumbprint, XXXX-XXXX code, and preserves sub-path htu', async () => {
    const key = await loadOrCreateDpopProofKey()
    expect(key.publicJwk.kty).toBe('EC')
    expect(key.publicJwk.crv).toBe('P-256')
    expect(key.thumbprint).toBe(await computeDpopJwkThumbprint(key.publicJwk))
    expect(key.verificationCode).toMatch(/^[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{4}-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{4}$/)
    expect(connectDeviceVerificationCode(key.thumbprint)).toBe(key.verificationCode)

    const subPathUrl = 'https://link.kivio-desktop.xyz/t/env-workstation/oauth/token?foo=1#frag'
    expect(normalizeDpopHtu(subPathUrl)).toBe(
      'https://link.kivio-desktop.xyz/t/env-workstation/oauth/token',
    )

    const proof = await createDpopProof({
      method: 'post',
      url: subPathUrl,
      accessToken: 'tok_live_123',
      key,
      nowMs: 1_700_000_000_000,
    })
    const [headerSeg, payloadSeg, sigSeg] = proof.split('.')
    expect(sigSeg?.length).toBeGreaterThan(20)

    const header = decodeJwtPart(headerSeg!)
    const payload = decodeJwtPart(payloadSeg!)
    expect(header.typ).toBe('dpop+jwt')
    expect(header.alg).toBe('ES256')
    expect(header.jwk).toEqual(key.publicJwk)
    expect(payload.htm).toBe('POST')
    expect(payload.htu).toBe(
      'https://link.kivio-desktop.xyz/t/env-workstation/oauth/token',
    )
    expect(payload.iat).toBe(1_700_000_000)
    expect(typeof payload.ath).toBe('string')
    expect(typeof payload.jti).toBe('string')
  })

  it('parses #pair= pairing links and immediately wipes window.location.hash via history.replaceState', () => {
    const parsedFull = parsePairingInput(
      'https://studio.local:8443/?label=Studio%20Mac#pair=KIVIO_PAIR_SECRET_99',
    )
    expect(parsedFull).toEqual({
      secret: 'KIVIO_PAIR_SECRET_99',
      hostUrl: 'https://studio.local:8443/',
      label: 'Studio Mac',
    })

    const replaceSpy = vi.spyOn(window.history, 'replaceState')
    window.history.replaceState(null, '', '/?host=https%3A%2F%2F10.0.0.8%3A9443#pair=SECRET_ONE_TIME')
    replaceSpy.mockClear()

    const consumed = consumeWindowPairingFragment()
    expect(consumed?.secret).toBe('SECRET_ONE_TIME')
    expect(consumed?.hostUrl).toBe('https://10.0.0.8:9443')
    expect(replaceSpy).toHaveBeenCalledTimes(1)
    expect(String(replaceSpy.mock.calls[0]?.[2] ?? '')).not.toContain('SECRET_ONE_TIME')
  })

  it('exchanges direct pairing code and renews DPoP token in-place within 60s pre-expiry window', async () => {
    let nowMs = 1_700_000_000_000
    const vault = createMemoryCredentialVault()
    const seenGrants: string[] = []

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input)
      if (url.endsWith('/api/v1/descriptor')) {
        return new Response(
          JSON.stringify({
            environmentId: 'env-mac-studio',
            label: 'Mac Studio',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'macos', arch: 'aarch64' },
            capabilities: { wsAckWindow: 16 },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/token')) {
        const body = JSON.parse(String(init?.body ?? '{}')) as { grant_type: string }
        seenGrants.push(body.grant_type)
        const token =
          body.grant_type === OAUTH_DPOP_RENEWAL_GRANT ? 'dpop_renewed_tok' : 'dpop_initial_tok'
        return new Response(
          JSON.stringify({
            access_token: token,
            token_type: 'DPoP',
            expires_in: 300,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      throw new Error(`Unexpected URL: ${url}`)
    }) as unknown as typeof fetch

    const auth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: fetchMock,
      now: () => nowMs,
      clientLabel: 'Test iPad',
      clientDeviceType: 'tablet',
    })

    const exchanged = await auth.exchangeDirectPairingCode({
      httpBaseUrl: 'https://studio.tailnet.ts.net:8443',
      pairingCode: 'PAIR-1234',
      expectedEnvironmentId: 'env-mac-studio',
    })
    expect(exchanged.credential.accessToken).toBe('dpop_initial_tok')
    expect(seenGrants).toEqual([OAUTH_TOKEN_EXCHANGE_GRANT])

    await vault.putDirect('conn-1', exchanged.credential)

    // 120s remaining (> 60s skew): reuses existing token without network call
    nowMs += 180_000
    const reused = await auth.ensureFreshDirectDpopToken(
      { connectionId: 'conn-1', httpBaseUrl: 'https://studio.tailnet.ts.net:8443' },
      'env-mac-studio',
    )
    expect(reused.accessToken).toBe('dpop_initial_tok')
    expect(seenGrants).toHaveLength(1)

    // 45s remaining (< 60s skew): triggers in-place DPoP renewal grant
    nowMs += 75_000
    const renewed = await auth.ensureFreshDirectDpopToken(
      { connectionId: 'conn-1', httpBaseUrl: 'https://studio.tailnet.ts.net:8443' },
      'env-mac-studio',
    )
    expect(renewed.accessToken).toBe('dpop_renewed_tok')
    expect(seenGrants).toEqual([OAUTH_TOKEN_EXCHANGE_GRANT, OAUTH_DPOP_RENEWAL_GRANT])
  })

  it('maps 403 approval_pending with short verification code and 401 clock_skew with server clock offset', async () => {
    const nowMs = 1_700_000_000_000
    const vault = createMemoryCredentialVault()
    const key = await loadOrCreateDpopProofKey()

    let mode: 'approval' | 'skew' = 'approval'
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.endsWith('/api/v1/descriptor')) {
        return new Response(
          JSON.stringify({
            environmentId: 'env-linux',
            label: 'Linux Rig',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'linux', arch: 'x86_64' },
            capabilities: {},
          }),
          { status: 200 },
        )
      }
      if (mode === 'approval') {
        return new Response(
          JSON.stringify({
            error: 'approval_pending',
            traceId: 'tr-approve-1',
          }),
          { status: 403 },
        )
      }
      return new Response(
        JSON.stringify({
          error: 'invalid_dpop_proof',
          dpopFailureReason: 'clock_skew',
          serverTimeMs: nowMs + 420_000,
          traceId: 'tr-skew-1',
        }),
        { status: 401 },
      )
    }) as unknown as typeof fetch

    const auth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: fetchMock,
      now: () => nowMs,
    })

    await expect(
      auth.exchangeDirectPairingCode({
        httpBaseUrl: 'https://linux.example.com',
        pairingCode: 'PAIR-APPROVE',
      }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      reason: 'approval-pending',
      verificationCode: key.verificationCode,
      failureCause: 'approval_pending',
    } satisfies Partial<ConnectionTransientError>)

    mode = 'skew'
    await expect(
      auth.exchangeDirectPairingCode({
        httpBaseUrl: 'https://linux.example.com',
        pairingCode: 'PAIR-SKEW',
      }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionBlockedError',
      reason: 'authentication',
      failureCause: 'clock_skew',
    } satisfies Partial<ConnectionBlockedError>)

    expect(getServerClockOffset('env-linux')).toBe(420_000)
  })

  it('handles OAuth Device Flow status, startDeviceAuth, pollDeviceToken, and registry.setCloudSession', async () => {
    expect(
      buildKivioLinkOAuthStartUrl({
        relayUrl: 'https://link.kivio-desktop.xyz/',
        provider: 'google',
        userCode: 'ABCD-1234',
      }),
    ).toBe(
      'https://link.kivio-desktop.xyz/api/v1/auth/google/start?user_code=ABCD-1234',
    )
    expect(
      buildKivioLinkOAuthStartUrl({
        relayUrl: 'https://link.kivio-desktop.xyz/',
        provider: 'google',
        userCode: 'ABCD-1234',
        prompt: 'select_account',
      }),
    ).toBe(
      'https://link.kivio-desktop.xyz/api/v1/auth/google/start?user_code=ABCD-1234&prompt=select_account',
    )

    let pollStep = 0
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url.endsWith('/api/v1/status')) {
        return new Response(
          JSON.stringify({
            ok: true,
            passwordAuthEnabled: false,
            oauthProviders: [
              { id: 'google', enabled: true },
              { id: 'github', enabled: false },
            ],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/device')) {
        return new Response(
          JSON.stringify({
            device_code: 'dc-unit-1',
            user_code: 'ZXCV-9876',
            verification_uri: 'https://link.kivio-desktop.xyz/device',
            verification_uri_complete:
              'https://link.kivio-desktop.xyz/device?user_code=ZXCV-9876',
            expires_in: 600,
            interval: 4,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/token')) {
        pollStep += 1
        if (pollStep === 1) {
          return new Response(
            JSON.stringify({
              code: 'authorization_pending',
              error: 'authorization_pending',
              message: 'Waiting for user approval.',
            }),
            { status: 400, headers: { 'Content-Type': 'application/json' } },
          )
        }
        if (pollStep === 2) {
          return new Response(
            JSON.stringify({
              access_token: 'oauth-session-tok-1',
              token_type: 'Bearer',
              expires_in: 3600,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          )
        }
        return new Response(
          JSON.stringify({
            code: 'expired_token',
            error: 'expired_token',
            message: 'Device code expired.',
          }),
          { status: 400, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/api/v1/environments')) {
        return new Response(
          JSON.stringify([
            {
              environmentId: 'env-oauth-adopted',
              label: 'OAuth Adopted Host',
              status: 'online',
            },
          ]),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/api/v1/environments/events')) {
        return new Response(JSON.stringify({ error: 'not_found' }), {
          status: 404,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      throw new Error(`Unexpected fetch URL: ${url}`)
    })

    const status = await kivioLinkCloudApi.status('https://link.kivio-desktop.xyz')
    expect(status.passwordAuthEnabled).toBe(false)
    expect(status.oauthProviders).toEqual([
      { id: 'google', enabled: true },
      { id: 'github', enabled: false },
    ])

    const deviceGrant = await kivioLinkCloudApi.startDeviceAuth({
      relayUrl: 'https://link.kivio-desktop.xyz',
    })
    expect(deviceGrant.deviceCode).toBe('dc-unit-1')
    expect(deviceGrant.userCode).toBe('ZXCV-9876')

    const firstPoll = await kivioLinkCloudApi.pollDeviceToken({
      relayUrl: 'https://link.kivio-desktop.xyz',
      deviceCode: deviceGrant.deviceCode,
    })
    expect(firstPoll).toEqual({ status: 'pending' })

    const secondPoll = await kivioLinkCloudApi.pollDeviceToken({
      relayUrl: 'https://link.kivio-desktop.xyz',
      deviceCode: deviceGrant.deviceCode,
    })
    expect(secondPoll).toMatchObject({
      status: 'approved',
      accessToken: 'oauth-session-tok-1',
      expiresIn: 3600,
    })

    await expect(
      kivioLinkCloudApi.pollDeviceToken({
        relayUrl: 'https://link.kivio-desktop.xyz',
        deviceCode: deviceGrant.deviceCode,
      }),
    ).rejects.toBeInstanceOf(KivioLinkHttpError)

    const registry = new EnvironmentRegistry({ vault: createMemoryCredentialVault() })
    await registry.setCloudSession({
      user: { id: 'u-oauth-1', email: 'oauth@eastforce.io', displayName: 'OAuth User' },
      accessToken: 'oauth-session-tok-1',
      relayUrl: 'https://link.kivio-desktop.xyz',
      expiresAt: Date.now() + 3_600_000,
    })
    expect(registry.getCloudAccessToken()).toBe('oauth-session-tok-1')
    expect(
      registry.getSnapshot().entries.some((e) => e.target.environmentId === 'env-oauth-adopted'),
    ).toBe(true)
    registry.dispose()
  })
})

describe('connection credentials during route changes', () => {
  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
    resetDpopKeyCacheForTest()
  })

  it.each(['remove', 'replace'])('ignores a renewal that completes after %s', async action => {
    const vault = createMemoryCredentialVault()
    const credential = { kind: 'DpopCredential', accessToken: 'first', expiresAtEpochMs: 1 } as const
    await vault.putDirect('machine', credential)
    const updated = { ...credential, accessToken: 'new-pair', expiresAtEpochMs: Date.now() + 100_000 }
    const auth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: async () => {
        if (action === 'remove') await vault.removeDirect('machine')
        else await vault.putDirect('machine', updated)
        return Response.json({ access_token: 'old-renewal', expires_in: 3600 })
      },
    })
    const route = { connectionId: 'machine', httpBaseUrl: 'https://mac.example.com' }
    await expect(auth.ensureFreshDirectDpopToken(route, 'mac')).rejects.toMatchObject({ name: 'AbortError' })
    expect(await vault.getDirect('machine')).toEqual(action === 'remove' ? null : updated)
  })

  it('never silently replaces an unreadable desktop device identity', async () => {
    const invoke = vi.fn().mockResolvedValueOnce('{bad key')
    vi.stubGlobal('__TAURI_INTERNALS__', { invoke })
    await expect(loadOrCreateDpopProofKey()).rejects.toThrow('设备身份')
    expect(invoke).toHaveBeenCalledTimes(1)
  })

  it('does not open the previous account’s cached route after a delayed credential read', async () => {
    const key = await loadOrCreateDpopProofKey()
    const vault = createMemoryCredentialVault()
    let cloud = { accountId: 'user', email: '', accessToken: 'before', relayUrl: 'https://relay.example.com' }
    vi.spyOn(vault, 'getRelayToken').mockImplementation(async () => {
      cloud = { ...cloud, accessToken: 'after' }
      return {
        environmentId: 'mac', label: 'Mac', accountId: 'user', dpopThumbprint: key.thumbprint,
        endpoint: { httpBaseUrl: 'https://old.example.com', wsBaseUrl: 'wss://old.example.com' },
        accessToken: 'old', expiresAtEpochMs: Date.now() + 1_000_000,
      }
    })
    const fetchImpl = vi.fn(async () => Response.json({ ticket: 'ticket', environmentId: 'mac' }))
    const auth = new EnvironmentAuthorizationService({ vault, getCloudSession: () => cloud, fetchImpl })
    vi.spyOn(kivioLinkCloudApi, 'connectEnvironment').mockRejectedValue(new Error('unexpected relay request'))
    await expect(auth.authorizeKivioLinkDpop({ expectedEnvironmentId: 'mac' })).rejects.toMatchObject({ name: 'AbortError' })
    expect(fetchImpl).not.toHaveBeenCalled()
    expect(kivioLinkCloudApi.connectEnvironment).not.toHaveBeenCalled()
  })

  it('parses refreshToken + expiresIn on login/register, maps 401 host updates to KivioLinkHttpError, and maps relay endpoint failures accurately', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url.endsWith('/api/v1/auth/login')) {
        return Response.json({
          user: { id: 'u-pw', email: 'pw@example.org' },
          accessToken: 'acc-pw',
          refresh_token: 'ref-pw',
          expires_in: 1800,
        })
      }
      if (url.endsWith('/api/v1/auth/register')) {
        return Response.json({
          user: { id: 'u-reg', email: 'reg@example.org' },
          accessToken: 'acc-reg',
          refreshToken: 'ref-reg',
          expiresIn: 3600,
        })
      }
      if (url.includes('/connect')) {
        return new Response(
          JSON.stringify({
            error: 'endpoint_request_failed',
            endpointFailure: 'origin_unreachable',
            message: 'Host origin did not respond',
          }),
          { status: 502, headers: { 'Content-Type': 'application/json' } },
        )
      }
      throw new Error(`Unexpected URL: ${url}`)
    })

    const loginRes = await kivioLinkCloudApi.login({
      relayUrl: 'https://relay.example.org',
      email: 'pw@example.org',
      password: 'secret',
    })
    expect(loginRes.refreshToken).toBe('ref-pw')
    expect(typeof loginRes.expiresAt).toBe('string')
    expect(Date.parse(String(loginRes.expiresAt))).toBeGreaterThan(Date.now() + 1_700_000)

    const regRes = await kivioLinkCloudApi.register({
      relayUrl: 'https://relay.example.org',
      email: 'reg@example.org',
      password: 'secret',
    })
    expect(regRes.refreshToken).toBe('ref-reg')
    expect(Date.parse(String(regRes.expiresAt))).toBeGreaterThan(Date.now() + 3_500_000)

    // Tauri 401 host update error is normalized into KivioLinkHttpError(401) for reactive refresh
    vi.stubGlobal('__TAURI_INTERNALS__', {
      invoke: vi.fn().mockRejectedValue('relay rejected enrollment (401 Unauthorized): invalid_bearer'),
    })
    const { hostKivioLinkApi } = await import('../api/environmentContracts')
    try {
      await expect(hostKivioLinkApi.update({ enabled: true })).rejects.toMatchObject({
        name: 'KivioLinkHttpError',
        status: 401,
        code: 'auth_invalid',
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }

    // 502 endpoint_request_failed with endpointFailure: origin_unreachable maps to server hop
    const auth = new EnvironmentAuthorizationService({
      vault: createMemoryCredentialVault(),
      getCloudSession: () => ({
        accountId: 'u-pw',
        email: 'pw@example.org',
        accessToken: 'acc-pw',
        relayUrl: 'https://relay.example.org',
      }),
    })
    await expect(
      auth.authorizeKivioLinkDpop({ expectedEnvironmentId: 'env-down' }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      hop: 'server',
      failureCause: 'origin_unreachable',
    })

    // environment_link_not_found maps to blocked not_linked
    vi.spyOn(kivioLinkCloudApi, 'connectEnvironment').mockRejectedValueOnce(
      new KivioLinkHttpError({
        status: 403,
        reason: 'environment_link_not_found',
        message: 'Environment link not found',
      }),
    )
    await expect(
      auth.authorizeKivioLinkDpop({ expectedEnvironmentId: 'env-gone' }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionBlockedError',
      failureCause: 'not_linked',
    })

    // 504 / timeout maps to failureCause: 'timeout'
    vi.spyOn(kivioLinkCloudApi, 'connectEnvironment').mockRejectedValueOnce(
      new KivioLinkHttpError({
        status: 504,
        endpointFailure: 'timeout',
        message: 'Gateway timeout',
      }),
    )
    await expect(
      auth.authorizeKivioLinkDpop({ expectedEnvironmentId: 'env-slow' }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      reason: 'timeout',
      failureCause: 'timeout',
    })
  })

  it('maps 401 session_expired_or_revoked to session_expired and treats relay bootstrap invalid_credential/already_used as transient', async () => {
    const vault = createMemoryCredentialVault()
    await vault.putDirect('conn-exp', {
      kind: 'DpopCredential',
      accessToken: 'old-tok',
      expiresAtEpochMs: Date.now() - 10_000,
    })
    const directAuth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input)
        if (url.endsWith('/api/v1/descriptor')) {
          return Response.json({
            environmentId: 'env-exp',
            label: 'Expired Host',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'linux', arch: 'x64' },
            capabilities: {},
          })
        }
        return new Response(
          JSON.stringify({ error: 'session_expired_or_revoked' }),
          { status: 401, headers: { 'Content-Type': 'application/json' } },
        )
      }) as typeof fetch,
    })
    await expect(
      directAuth.ensureFreshDirectDpopToken(
        { connectionId: 'conn-exp', httpBaseUrl: 'https://expired.example.org' },
        'env-exp',
      ),
    ).rejects.toMatchObject({
      _tag: 'ConnectionBlockedError',
      reason: 'authentication',
      failureCause: 'session_expired',
    })

    // Relay /oauth/token 401 already_used -> ConnectionTransientError (not permanent block)
    vi.spyOn(kivioLinkCloudApi, 'connectEnvironment').mockResolvedValueOnce({
      environmentId: 'env-race',
      endpoint: {
        httpBaseUrl: 'https://relay.example.org/t/env-race',
        wsBaseUrl: 'wss://relay.example.org/t/env-race',
      },
      credential: 'one-time-boot',
      expiresAt: Date.now() + 60_000,
    })
    const relayAuth = new EnvironmentAuthorizationService({
      vault: createMemoryCredentialVault(),
      getCloudSession: () => ({
        accountId: 'u-1',
        email: 'u-1@example.org',
        accessToken: 'tok-1',
        relayUrl: 'https://relay.example.org',
      }),
      fetchImpl: (async (input: RequestInfo | URL) => {
        const url = String(input)
        if (url.endsWith('/api/v1/descriptor')) {
          return Response.json({
            environmentId: 'env-race',
            label: 'Race Host',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'linux', arch: 'x64' },
            capabilities: {},
          })
        }
        return new Response(
          JSON.stringify({ error: 'already_used' }),
          { status: 401, headers: { 'Content-Type': 'application/json' } },
        )
      }) as typeof fetch,
    })
    await expect(
      relayAuth.authorizeKivioLinkDpop({ expectedEnvironmentId: 'env-race' }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      reason: 'remote-unavailable',
      via: 'relay',
    })
  })

  it('validates normalizeTlsFingerprint and extracts optional &fp=/&pin= in parsePairingInput & consumeWindowPairingFragment', () => {
    const upperFp = `SHA256:${'AB12CD34'.repeat(8)}`
    const lowerFp = upperFp.toLowerCase()
    expect(normalizeTlsFingerprint(upperFp)).toBe(lowerFp)
    expect(normalizeTlsFingerprint(`  ${lowerFp}  `)).toBe(lowerFp)
    expect(normalizeTlsFingerprint('sha256:abcd')).toBeUndefined()
    expect(normalizeTlsFingerprint(`sha1:${'ab'.repeat(32)}`)).toBeUndefined()
    expect(normalizeTlsFingerprint(`sha256:${'zz'.repeat(32)}`)).toBeUndefined()
    expect(normalizeTlsFingerprint(null)).toBeUndefined()

    const parsedFull = parsePairingInput(
      `https://192.168.1.50:3774/#pair=CODE-7788&fp=${upperFp}`,
    )
    expect(parsedFull).toEqual({
      secret: 'CODE-7788',
      hostUrl: 'https://192.168.1.50:3774/',
      label: null,
      tlsFingerprint: lowerFp,
    })

    const parsedPin = parsePairingInput(
      `#pair=CODE-9900&pin=${lowerFp}`,
      'https://192.168.1.50:3774',
    )
    expect(parsedPin).toEqual({
      secret: 'CODE-9900',
      hostUrl: 'https://192.168.1.50:3774',
      label: null,
      tlsFingerprint: lowerFp,
    })

    const parsedBadFp = parsePairingInput('https://192.168.1.50:3774/#pair=CODE-1111&fp=bad')
    expect(parsedBadFp).toEqual({
      secret: 'CODE-1111',
      hostUrl: 'https://192.168.1.50:3774/',
      label: null,
    })

    let replacedUrl = ''
    const fakeWin = {
      location: {
        origin: 'https://192.168.1.50:3774',
        pathname: '/',
        search: '',
        hash: `#pair=SCRUB-PIN&fp=${upperFp}`,
      } as Location,
      history: {
        state: null,
        replaceState: (_state: unknown, _title: string, url?: string | URL | null) => {
          replacedUrl = String(url ?? '')
        },
      } as History,
    }
    const consumed = consumeWindowPairingFragment(fakeWin)
    expect(consumed).toEqual({
      secret: 'SCRUB-PIN',
      hostUrl: 'https://192.168.1.50:3774',
      label: null,
      tlsFingerprint: lowerFp,
    })
    expect(replacedUrl).toBe('/')
  })

  it('routes Desktop pinned-TLS direct connections through local 127.0.0.1 proxy while signing DPoP htu with canonical remote https:// URL', async () => {
    const fp = `sha256:${'a1b2c3d4'.repeat(8)}`
    const remoteHttps = 'https://192.168.1.50:3774/'
    const localProxyHttp = 'http://127.0.0.1:54321/'
    const localProxyWs = 'ws://127.0.0.1:54321/'

    const connectPinnedTls = vi.fn(async (remoteUrl: string, fingerprint: string) => ({
      proxyId: 'px-lan-1',
      remoteHttpBaseUrl: remoteUrl,
      tlsFingerprint: fingerprint,
      localHttpBaseUrl: localProxyHttp,
      localWsBaseUrl: localProxyWs,
    }))
    const disconnectPinnedTls = vi.fn(async () => {})

    const fetchedRequests: Array<{ url: string; htu?: string; method: string }> = []
    const fetchMock: typeof fetch = async (input, init) => {
      const url = String(input)
      const headers = new Headers(init?.headers)
      const dpop = headers.get('DPoP')
      const htu = dpop ? String(decodeJwtPart(dpop.split('.')[1]!).htu) : undefined
      fetchedRequests.push({ url, htu, method: init?.method ?? 'GET' })

      if (url.endsWith('/api/v1/descriptor')) {
        return Response.json({
          environmentId: 'env-lan-tls',
          label: 'Studio TLS',
          serverVersion: '4.1.0',
          protocolVersion: 1,
          platform: { os: 'darwin', arch: 'arm64' },
          capabilities: {},
        })
      }
      if (url.endsWith('/oauth/token')) {
        return Response.json({ access_token: 'tok-lan-tls-1', expires_in: 3600 })
      }
      if (url.endsWith('/api/v1/auth/ws-ticket')) {
        return Response.json({ ticket: 'ws-ticket-lan-1' })
      }
      if (url.endsWith('/api/v1/rpc')) {
        return Response.json({ ok: true })
      }
      return new Response('Not found', { status: 404 })
    }

    const openedSocketUrls: string[] = []
    const createWebSocket = (url: string): WebSocketLike => {
      openedSocketUrls.push(url)
      const ws: WebSocketLike = {
        readyState: 1,
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
        send: () => {},
        close: () => {},
      }
      queueMicrotask(() => {
        ws.onopen?.({})
        ws.onmessage?.({
          data: JSON.stringify({
            type: 'hello',
            protocolVersion: 1,
            environmentId: 'env-lan-tls',
          }),
        })
      })
      return ws
    }

    const vault = createMemoryCredentialVault()
    const auth = new EnvironmentAuthorizationService({
      vault,
      connectPinnedTls,
      disconnectPinnedTls,
      fetchImpl: fetchMock,
    })

    // 1. Pairing over pinned-TLS signs /oauth/token htu with remote https:// while fetching local 127.0.0.1 proxy
    const exchanged = await auth.exchangeDirectPairingCode({
      httpBaseUrl: remoteHttps,
      pairingCode: 'PAIR-TLS',
      tlsFingerprint: fp,
    })
    expect(connectPinnedTls).toHaveBeenCalledWith(remoteHttps, fp)
    expect(fetchedRequests.find((r) => r.url.endsWith('/oauth/token'))).toEqual({
      url: 'http://127.0.0.1:54321/oauth/token',
      htu: 'https://192.168.1.50:3774/oauth/token',
      method: 'POST',
    })
    await vault.putDirect('direct:env-lan-tls', exchanged.credential)

    // 2. Driver connects over pinned-TLS direct route
    const driver = createConnectionDriver({
      auth,
      fetchImpl: fetchMock,
      createWebSocket,
    })
    const lease = await driver.connect(
      {
        target: {
          kind: 'Direct',
          environmentId: 'env-lan-tls',
          label: 'Studio TLS',
          connectionId: 'direct:env-lan-tls',
        },
        profile: {
          kind: 'DirectProfile',
          connectionId: 'direct:env-lan-tls',
          environmentId: 'env-lan-tls',
          label: 'Studio TLS',
          httpBaseUrl: remoteHttps,
          wsBaseUrl: 'wss://192.168.1.50:3774/',
          tlsFingerprint: fp,
        },
        enabled: true,
      },
      () => {},
    )

    expect(lease.prepared.httpBaseUrl).toBe(localProxyHttp)
    expect(lease.prepared.dpopBaseUrl).toBe(remoteHttps)
    expect(lease.prepared.tlsFingerprint).toBe(fp)
    expect(lease.prepared.pinnedTlsProxyId).toBe('px-lan-1')

    // WS ticket POST used local proxy URL with remote https:// htu
    expect(fetchedRequests.find((r) => r.url.endsWith('/api/v1/auth/ws-ticket'))).toEqual({
      url: 'http://127.0.0.1:54321/api/v1/auth/ws-ticket',
      htu: 'https://192.168.1.50:3774/api/v1/auth/ws-ticket',
      method: 'POST',
    })

    // WebSocket connected to local proxy ws://127.0.0.1:54321/ws/v1 while dpop query proof signed https://192.168.1.50:3774/ws/v1
    expect(openedSocketUrls).toHaveLength(1)
    const wsUrl = new URL(openedSocketUrls[0]!)
    expect(wsUrl.origin).toBe('ws://127.0.0.1:54321')
    expect(wsUrl.pathname).toBe('/ws/v1')
    const wsDpopPayload = decodeJwtPart(wsUrl.searchParams.get('dpop')!.split('.')[1]!)
    expect(wsDpopPayload.htu).toBe('https://192.168.1.50:3774/ws/v1')
    expect(wsDpopPayload.htm).toBe('GET')

    // Live RPC call fetches http://127.0.0.1:54321/api/v1/rpc while signing https://192.168.1.50:3774/api/v1/rpc
    const rpcRes = await lease.session.invokeRpc<{ ok: boolean }>('ping_test')
    expect(rpcRes).toEqual({ ok: true })
    expect(fetchedRequests.find((r) => r.url.endsWith('/api/v1/rpc'))).toEqual({
      url: 'http://127.0.0.1:54321/api/v1/rpc',
      htu: 'https://192.168.1.50:3774/api/v1/rpc',
      method: 'POST',
    })

    // Releasing unused proxies disconnects px-lan-1
    await auth.releaseUnusedPinnedTlsProxies(new Set())
    expect(disconnectPinnedTls).toHaveBeenCalledWith('px-lan-1')

    lease.cleanup()
  })

  it('evicts stale pinned-TLS proxy cache and obtains a fresh proxy lease after a local loopback transport failure', async () => {
    const fp = `sha256:${'b2c3d4e5'.repeat(8)}`
    const remoteHttps = 'https://192.168.1.60:3774/'

    let proxySeq = 0
    let deadPort = 55001
    const connectPinnedTls = vi.fn(async (remoteUrl: string, fingerprint: string) => {
      proxySeq += 1
      const port = 55000 + proxySeq
      return {
        proxyId: `px-lease-${proxySeq}`,
        remoteHttpBaseUrl: remoteUrl,
        tlsFingerprint: fingerprint,
        localHttpBaseUrl: `http://127.0.0.1:${port}/`,
        localWsBaseUrl: `ws://127.0.0.1:${port}/`,
      }
    })
    const disconnectPinnedTls = vi.fn(async () => {})

    let port1Alive = true
    const fetchMock: typeof fetch = async (input) => {
      const url = String(input)
      if (url.includes(`:${deadPort}/`) && !port1Alive) {
        throw new TypeError('Failed to fetch: ECONNREFUSED 127.0.0.1')
      }
      if (url.endsWith('/api/v1/descriptor')) {
        return Response.json({
          environmentId: 'env-proxy-recover',
          label: 'Studio Recover',
          serverVersion: '4.1.0',
          protocolVersion: 1,
          platform: { os: 'darwin', arch: 'arm64' },
          capabilities: {},
        })
      }
      if (url.endsWith('/api/v1/auth/ws-ticket')) {
        return Response.json({ ticket: 'ws-ticket-recover' })
      }
      if (url.endsWith('/api/v1/rpc')) {
        return Response.json({ recovered: true })
      }
      return new Response('Not found', { status: 404 })
    }

    const createWebSocket = (): WebSocketLike => {
      const ws: WebSocketLike = {
        readyState: 1,
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
        send: () => {},
        close: () => {},
      }
      queueMicrotask(() => {
        ws.onopen?.({})
        ws.onmessage?.({
          data: JSON.stringify({
            type: 'hello',
            protocolVersion: 1,
            environmentId: 'env-proxy-recover',
          }),
        })
      })
      return ws
    }

    const vault = createMemoryCredentialVault()
    await vault.putDirect('direct:env-proxy-recover', {
      kind: 'DpopCredential',
      accessToken: 'tok-recover-1',
      expiresAtEpochMs: Date.now() + 3_600_000,
    })

    const auth = new EnvironmentAuthorizationService({
      vault,
      connectPinnedTls,
      disconnectPinnedTls,
      fetchImpl: fetchMock,
    })
    const driver = createConnectionDriver({
      auth,
      fetchImpl: fetchMock,
      createWebSocket,
    })
    const entry = {
      target: {
        kind: 'Direct' as const,
        environmentId: 'env-proxy-recover',
        label: 'Studio Recover',
        connectionId: 'direct:env-proxy-recover',
      },
      profile: {
        kind: 'DirectProfile' as const,
        connectionId: 'direct:env-proxy-recover',
        environmentId: 'env-proxy-recover',
        label: 'Studio Recover',
        httpBaseUrl: remoteHttps,
        wsBaseUrl: 'wss://192.168.1.60:3774/',
        tlsFingerprint: fp,
      },
      enabled: true,
    }

    // 1. Initial connection establishes px-lease-1 (port 55001)
    const lease1 = await driver.connect(entry, () => {})
    expect(connectPinnedTls).toHaveBeenCalledTimes(1)
    expect(lease1.prepared.httpBaseUrl).toBe('http://127.0.0.1:55001/')

    // 2. Local loopback proxy 55001 dies -> RPC transport failure invalidates px-lease-1
    port1Alive = false
    await expect(lease1.session.invokeRpc('ping_dead')).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      reason: 'transport',
    })
    expect(disconnectPinnedTls).toHaveBeenCalledWith('px-lease-1')
    lease1.cleanup()

    // 3. Next connection attempt transparently calls connectPinnedTls again and gets fresh px-lease-2 (port 55002)
    deadPort = 55001
    const lease2 = await driver.connect(entry, () => {})
    expect(connectPinnedTls).toHaveBeenCalledTimes(2)
    expect(lease2.prepared.httpBaseUrl).toBe('http://127.0.0.1:55002/')
    expect(lease2.prepared.pinnedTlsProxyId).toBe('px-lease-2')
    await expect(lease2.session.invokeRpc('ping_alive')).resolves.toEqual({ recovered: true })

    lease2.cleanup()
  })
})
