import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  connectOverRoutes,
  type ConnectionDriver,
  type EnvironmentConnectionLease,
  type RouteCheck,
  type RoutePreflight,
} from './driver'
import type { ConnectionCatalogEntry, ConnectionRoute, PreparedConnection } from './model'
import {
  connectionRouteId,
  connectionRouteKind,
  connectionRouteLabelText,
  connectionRoutes,
  entryWithRoutes,
  insertRoute,
  isDirectUploadConnection,
  mergeLearnedRoutes,
  ROUTE_KIND_RANK,
  routeKeepsItsHost,
  routesAfterSignOut,
  routeTlsFingerprint,
  sendsTokenInClear,
  usableRoutes,
} from './routes'
import type { EnvironmentRpcSession } from './session'
import { EnvironmentSupervisor } from './supervisor'

function makeDirectRoute(
  envId: string,
  connectionId: string,
  httpBaseUrl: string,
  opts?: {
    network?: 'tailscale'
    learned?: boolean
    authorization?: 'kivio-link'
    pairedOver?: 'kivio-link'
  },
): ConnectionRoute {
  const wsBaseUrl = httpBaseUrl.replace(/^http/, 'ws')
  return {
    target: {
      kind: 'Direct',
      environmentId: envId,
      label: 'Studio',
      connectionId,
    },
    profile: {
      kind: 'DirectProfile',
      connectionId,
      environmentId: envId,
      label: 'Studio',
      httpBaseUrl,
      wsBaseUrl,
      ...opts,
    },
  }
}

function makeRelayRoute(envId: string): ConnectionRoute {
  return {
    target: {
      kind: 'KivioLink',
      environmentId: envId,
      label: 'Studio',
    },
    profile: null,
  }
}

function makeFakeSession(prepared: PreparedConnection): EnvironmentRpcSession {
  return {
    prepared,
    ready: Promise.resolve({ protocolVersion: 1, environmentId: prepared.environmentId }),
    closed: new Promise(() => {}),
    getInboundFrames: () => 5,
    isAwaitingReply: () => false,
    updateHttpAuthorization: vi.fn(),
    probe: vi.fn(async () => {}),
    sendFrame: vi.fn(),
    subscribeFrames: () => () => {},
    onEndpointsReported: () => () => {},
    invokeRpc: vi.fn(async () => ({}) as never),
    fetchAuthorized: vi.fn(async () => new Response('{}', { status: 200 })),
    close: vi.fn(),
  }
}

describe('Multi-Route Priority, Anti-Downgrade, 500ms Head-Start Racing & 60s Hot-Switching', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('ranks route priorities strictly: loopback > lan > tailnet/vpn > public > ssh > kivio-link', () => {
    const loopback = makeDirectRoute('env-1', 'c-loop', 'http://127.0.0.1:8787')
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const tailnet = makeDirectRoute('env-1', 'c-ts', 'https://studio.tail123.ts.net', {
      network: 'tailscale',
    })
    const pub = makeDirectRoute('env-1', 'c-pub', 'https://kivio.example.com')
    const ssh: ConnectionRoute = {
      target: { kind: 'Ssh', environmentId: 'env-1', label: 'Studio', connectionId: 'c-ssh' },
      profile: {
        kind: 'SshProfile',
        connectionId: 'c-ssh',
        environmentId: 'env-1',
        label: 'Studio',
        target: { alias: 'studio', hostname: 'studio.internal' },
      },
    }
    const relay = makeRelayRoute('env-1')

    expect(ROUTE_KIND_RANK[connectionRouteKind(loopback)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(lan)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(lan)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(tailnet)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(tailnet)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(pub)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(pub)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(ssh)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(ssh)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(relay)],
    )

    let ordered: ReadonlyArray<ConnectionRoute> = [relay]
    for (const candidate of [ssh, pub, tailnet, lan, loopback]) {
      ordered = insertRoute(ordered, candidate)
    }
    expect(ordered.map(connectionRouteKind)).toEqual([
      'loopback',
      'lan',
      'tailnet',
      'public',
      'ssh',
      'kivio-link',
    ])
  })

  it('rejects loopback in mergeLearnedRoutes and blocks HTTPS/Tailscale token downgrade to plain HTTP LAN', () => {
    const httpsPublic = makeDirectRoute('env-1', 'c-https', 'https://studio.example.com')
    const relay = makeRelayRoute('env-1')
    const baseEntry: ConnectionCatalogEntry = entryWithRoutes(
      { target: httpsPublic.target, profile: httpsPublic.profile, enabled: true },
      [httpsPublic, relay],
    )

    // Learned from HTTPS route: loopback MUST be ignored, and plain HTTP LAN MUST NOT share the HTTPS credential!
    const mergedFromHttps = mergeLearnedRoutes({
      entry: baseEntry,
      activeRoute: httpsPublic,
      allowInsecure: true,
      reported: [
        { httpBaseUrl: 'http://127.0.0.1:8787' },
        { httpBaseUrl: 'http://192.168.1.88:8787' },
        { httpBaseUrl: 'https://studio.tail99.ts.net' },
      ],
    })
    expect(mergedFromHttps).not.toBeNull()
    const kinds = mergedFromHttps!.map(connectionRouteKind)
    expect(kinds).not.toContain('loopback')
    expect(kinds).not.toContain('lan')
    expect(kinds).toContain('tailnet')

    // Direct verification of sendsTokenInClear on a forged learned plain-HTTP route referencing c-https
    const forgedHttpLan = makeDirectRoute(
      'env-1',
      'learned:env-1:http://192.168.1.88:8787@c-https',
      'http://192.168.1.88:8787',
      { learned: true },
    )
    const entryWithForged = entryWithRoutes(baseEntry, [forgedHttpLan, httpsPublic, relay])
    expect(sendsTokenInClear(connectionRoutes(entryWithForged), forgedHttpLan)).toBe(true)
    expect(usableRoutes(entryWithForged).map((r) => connectionRouteId(r.target))).toEqual([
      'c-https',
      'kivio-link',
    ])
  })

  it('cleans up kivio-link, relay-learned, and pairedOver kivio-link routes on sign-out while preserving manual direct routes', () => {
    const manualDirect = makeDirectRoute('env-1', 'c-manual', 'https://manual.example.com')
    const pairedOverRelay = makeDirectRoute('env-1', 'c-paired', 'http://192.168.1.50:8787', {
      pairedOver: 'kivio-link',
    })
    const relayLearned = makeDirectRoute('env-1', 'learned:env-1:http://192.168.1.51:8787', 'http://192.168.1.51:8787', {
      learned: true,
      authorization: 'kivio-link',
    })
    const relay = makeRelayRoute('env-1')

    const remaining = routesAfterSignOut([pairedOverRelay, relayLearned, manualDirect, relay])
    expect(remaining).toEqual([manualDirect])
  })

  it('connectOverRoutes gives direct routes a 500ms head-start and immediately advances to Kivio Link when LAN is silent', async () => {
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const relay = makeRelayRoute('env-1')
    const entry: ConnectionCatalogEntry = entryWithRoutes(
      { target: lan.target, profile: lan.profile, enabled: true },
      [lan, relay],
    )

    const connectedOrder: string[] = []
    const connectPromise = connectOverRoutes({
      entry,
      headStartMs: 500,
      checkRoute: async (route) => {
        if (route.target.kind === 'KivioLink') return 'unchecked'
        // LAN is unreachable away from home (takes 2500ms to time out)
        await new Promise((resolve) => setTimeout(resolve, 2_500))
        return 'silent'
      },
      connectRoute: async (route) => {
        const id = connectionRouteId(route.target)
        connectedOrder.push(id)
        const prepared: PreparedConnection = {
          environmentId: 'env-1',
          label: 'Studio',
          target: route.target,
          httpBaseUrl: 'https://link.kivio-desktop.xyz/t/env-1',
          socketUrl: 'wss://link.kivio-desktop.xyz/t/env-1/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'tok' },
        }
        return {
          prepared,
          session: makeFakeSession(prepared),
          cleanup: () => {},
        }
      },
    })

    // At 499ms, head-start is still waiting for LAN
    await vi.advanceTimersByTimeAsync(499)
    expect(connectedOrder).toEqual([])

    // At 500ms, head-start expires and immediately dials Kivio Link without waiting 2500ms!
    await vi.advanceTimersByTimeAsync(2)
    const lease = await connectPromise
    expect(connectedOrder).toEqual(['kivio-link'])
    expect(lease.prepared.target.kind).toBe('KivioLink')
  })

  it('EnvironmentSupervisor seamlessly hot-switches from Kivio Link up to LAN on the 60s background upgrade check', async () => {
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const relay = makeRelayRoute('env-1')
    const entry: ConnectionCatalogEntry = entryWithRoutes(
      { target: lan.target, profile: lan.profile, enabled: true },
      [lan, relay],
    )

    let lanReachable = false
    let nowMs = 1_000_000

    const driver: ConnectionDriver = {
      connect: vi.fn(async (targetEntry, reportProgress): Promise<EnvironmentConnectionLease> => {
        const chosen =
          lanReachable && connectionRoutes(targetEntry)[0]?.target.kind === 'Direct'
            ? lan
            : relay
        const prepared: PreparedConnection = {
          environmentId: 'env-1',
          label: 'Studio',
          target: chosen.target,
          httpBaseUrl:
            chosen.target.kind === 'Direct'
              ? 'http://192.168.1.40:8787'
              : 'https://link.kivio-desktop.xyz/t/env-1',
          socketUrl: 'ws://192.168.1.40:8787/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'tok' },
        }
        const session = makeFakeSession(prepared)
        reportProgress({ stage: 'opening', prepared, session })
        return {
          prepared,
          session,
          cleanup: vi.fn(),
          refusedRouteIds: [],
        }
      }),
      preflight: vi.fn(async (_entry, route): Promise<RoutePreflight> => {
        if (connectionRouteId(route.target) === 'c-lan') {
          return lanReachable ? 'ready' : 'silent'
        }
        return 'ready'
      }),
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }

    const supervisor = new EnvironmentSupervisor({
      entry,
      driver,
      now: () => nowMs,
      betterRouteCheckIntervalMs: 60_000,
    })

    await vi.advanceTimersByTimeAsync(10)
    expect(supervisor.getState().phase).toBe('connected')
    expect(supervisor.getState().activeRouteId).toBe('kivio-link')

    // Return home to Wi-Fi: LAN becomes reachable at the 60s background upgrade interval
    lanReachable = true
    nowMs += 60_000
    await vi.advanceTimersByTimeAsync(60_000)

    expect(supervisor.getState().phase).toBe('connected')
    expect(supervisor.getState().activeRouteId).toBe('c-lan')
    supervisor.dispose()
  })

  it('blocks Kivio Link OwnerFullDevice token downgrade to plain HTTP LAN/public learned routes while allowing HTTPS and Tailscale', async () => {
    const relay = makeRelayRoute('env-1')
    const persistedHttpLan = makeDirectRoute(
      'env-1',
      'learned:env-1:http://192.168.1.51:3773',
      'http://192.168.1.51:3773',
      { learned: true, authorization: 'kivio-link' },
    )
    const persistedHttpPublic = makeDirectRoute(
      'env-1',
      'learned:env-1:http://studio.example.com:3773',
      'http://studio.example.com:3773',
      { learned: true, authorization: 'kivio-link' },
    )
    const httpsLan = makeDirectRoute(
      'env-1',
      'learned:env-1:https://192.168.1.51:3773',
      'https://192.168.1.51:3773',
      { learned: true, authorization: 'kivio-link' },
    )
    const tailscaleHttp = makeDirectRoute(
      'env-1',
      'learned:env-1:http://100.64.0.12:3773',
      'http://100.64.0.12:3773',
      { learned: true, authorization: 'kivio-link', network: 'tailscale' },
    )
    const tailscaleMagicDns = makeDirectRoute(
      'env-1',
      'learned:env-1:http://studio.tail99.ts.net:3773',
      'http://studio.tail99.ts.net:3773',
      { learned: true, authorization: 'kivio-link' },
    )

    const allRoutes = [persistedHttpLan, persistedHttpPublic, httpsLan, tailscaleHttp, tailscaleMagicDns, relay]
    expect(sendsTokenInClear(allRoutes, persistedHttpLan)).toBe(true)
    expect(sendsTokenInClear(allRoutes, persistedHttpPublic)).toBe(true)
    expect(sendsTokenInClear(allRoutes, httpsLan)).toBe(false)
    expect(sendsTokenInClear(allRoutes, tailscaleHttp)).toBe(false)
    expect(sendsTokenInClear(allRoutes, tailscaleMagicDns)).toBe(false)

    // usableRoutes strips persisted plain-HTTP Kivio Link learned routes from disk catalogs.
    const diskEntry = entryWithRoutes(
      { target: persistedHttpLan.target, profile: persistedHttpLan.profile, enabled: true },
      [persistedHttpLan, persistedHttpPublic, relay],
    )
    expect(usableRoutes(diskEntry).map((r) => connectionRouteId(r.target))).toEqual(['kivio-link'])

    // mergeLearnedRoutes from KivioLink rejects plain HTTP LAN/public even when allowInsecure=true,
    // prunes any legacy persisted plain-HTTP Kivio Link route, and keeps HTTPS + Tailscale endpoints.
    const merged = mergeLearnedRoutes({
      entry: diskEntry,
      activeRoute: relay,
      allowInsecure: true,
      reported: [
        { httpBaseUrl: 'http://127.0.0.1:3773' },
        { httpBaseUrl: 'http://192.168.1.51:3773', kind: 'lan' },
        { httpBaseUrl: 'http://studio.example.com:3773', kind: 'public' },
        { httpBaseUrl: 'http://100.64.0.12:3773', kind: 'tailnet' },
        { httpBaseUrl: 'https://192.168.1.52:3773', kind: 'lan' },
      ],
    })
    expect(merged).not.toBeNull()
    const mergedUrls = merged!
      .map((r) => (r.profile?.kind === 'DirectProfile' ? r.profile.httpBaseUrl : r.target.kind))
    expect(mergedUrls).not.toContain('http://127.0.0.1:3773/')
    expect(mergedUrls).not.toContain('http://192.168.1.51:3773/')
    expect(mergedUrls).not.toContain('http://studio.example.com:3773/')
    expect(mergedUrls).toContain('http://100.64.0.12:3773/')
    expect(mergedUrls).toContain('https://192.168.1.52:3773/')

    // EnvironmentSupervisor background better-route check must NEVER preflight or upgrade to
    // a persisted plain-HTTP Kivio Link learned route.
    const preflightSpy = vi.fn(async (): Promise<RoutePreflight> => 'ready')
    const driver: ConnectionDriver = {
      connect: vi.fn(async (): Promise<EnvironmentConnectionLease> => {
        const prepared: PreparedConnection = {
          environmentId: 'env-1',
          label: 'Studio',
          target: relay.target,
          httpBaseUrl: 'https://link.kivio-desktop.xyz/t/env-1',
          socketUrl: 'wss://link.kivio-desktop.xyz/t/env-1/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'tok' },
        }
        return {
          prepared,
          session: makeFakeSession(prepared),
          cleanup: vi.fn(),
          refusedRouteIds: [],
        }
      }),
      preflight: preflightSpy,
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }
    const supervisor = new EnvironmentSupervisor({
      entry: diskEntry,
      driver,
      betterRouteCheckIntervalMs: 60_000,
    })
    await vi.advanceTimersByTimeAsync(10)
    expect(supervisor.getState().activeRouteId).toBe('kivio-link')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(preflightSpy).not.toHaveBeenCalled()
    expect(supervisor.getState().activeRouteId).toBe('kivio-link')
    supervisor.dispose()
  })

  it('gates self-signed tlsFingerprint learned routes behind allowPinnedTls, supports fingerprint rotation, and labels LAN HTTPS routes', () => {
    const fp1 = `sha256:${'11223344'.repeat(8)}`
    const fp2 = `sha256:${'55667788'.repeat(8)}`
    const relay = makeRelayRoute('env-1')
    const baseEntry: ConnectionCatalogEntry = {
      target: relay.target,
      profile: null,
      enabled: true,
    }

    // Plain browser mode (allowPinnedTls: false) MUST skip self-signed tlsFingerprint endpoints
    const browserMerged = mergeLearnedRoutes({
      entry: baseEntry,
      activeRoute: relay,
      allowInsecure: true,
      allowPinnedTls: false,
      reported: [
        { httpBaseUrl: 'https://192.168.1.50:3774', kind: 'lan', tlsFingerprint: fp1 },
      ],
    })
    expect(browserMerged).toBeNull()

    // Desktop mode (allowPinnedTls: true) learns https://<lan>:<port> + persists normalized tlsFingerprint
    const desktopMerged = mergeLearnedRoutes({
      entry: baseEntry,
      activeRoute: relay,
      allowInsecure: false,
      allowPinnedTls: true,
      reported: [
        { httpBaseUrl: 'https://192.168.1.50:3774', kind: 'lan', tlsFingerprint: fp1.toUpperCase() },
        // Malformed fingerprint or http: with fingerprint must be rejected
        { httpBaseUrl: 'https://192.168.1.51:3774', kind: 'lan', tlsFingerprint: 'sha256:short' },
        { httpBaseUrl: 'http://192.168.1.52:3774', kind: 'lan', tlsFingerprint: fp1 },
      ],
    })
    expect(desktopMerged).not.toBeNull()
    expect(desktopMerged).toHaveLength(2)
    const learnedLanTls = desktopMerged![0]!
    expect(connectionRouteKind(learnedLanTls)).toBe('lan')
    expect(routeTlsFingerprint(learnedLanTls)).toBe(fp1)
    expect(routeKeepsItsHost(learnedLanTls)).toBe(true)
    expect(connectionRouteLabelText(learnedLanTls, true)).toBe('局域网 HTTPS')
    expect(connectionRouteLabelText(learnedLanTls, false)).toBe('LAN HTTPS')
    expect(
      isDirectUploadConnection({
        target: learnedLanTls.target,
        httpBaseUrl: 'http://127.0.0.1:54321/',
        dpopBaseUrl: 'https://192.168.1.50:3774/',
        tlsFingerprint: fp1,
      }),
    ).toBe(true)

    // Fingerprint rotation on the same learned address updates the stored tlsFingerprint
    const entryWithPinned = entryWithRoutes(baseEntry, desktopMerged!)
    const rotated = mergeLearnedRoutes({
      entry: entryWithPinned,
      activeRoute: relay,
      allowInsecure: false,
      allowPinnedTls: true,
      reported: [
        { httpBaseUrl: 'https://192.168.1.50:3774', kind: 'lan', tlsFingerprint: fp2 },
      ],
    })
    expect(rotated).not.toBeNull()
    expect(routeTlsFingerprint(rotated![0]!)).toBe(fp2)
  })
})
