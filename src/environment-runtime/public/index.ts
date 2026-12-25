export {
  AVAILABLE_CONNECTION_STATE,
  ConnectionBlockedError,
  connectionProjectionPhase,
  ConnectionTransientError,
  deriveFallbackSessionTier,
  DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS,
  hasFullDeviceAccess,
  isConnectionAttemptError,
  isHostCredentialRefusal,
  scopedEntityKey,
  supportsHostPhysicalFeatures,
  type ConnectionAttemptError,
  type ConnectionAttemptStage,
  type ConnectionBlockedReason,
  type ConnectionCatalogEntry,
  type ConnectionCredential,
  type ConnectionFailureCause,
  type ConnectionHop,
  type ConnectionProfile,
  type ConnectionProjectionPhase,
  type ConnectionRoute,
  type ConnectionTarget,
  type ConnectionTransientReason,
  type DirectConnectionProfile,
  type DirectConnectionTarget,
  type EnvironmentId,
  type EnvironmentOwnershipBucket,
  type KivioLinkConnectionTarget,
  type NetworkStatus,
  type PreparedConnection,
  type PreparedHttpAuthorization,
  type PrimaryLocalTarget,
  type ScopedEntityRef,
  type SshConnectionProfile,
  type SshConnectionTarget,
  type SupervisorConnectionPhase,
  type SupervisorConnectionState,
} from '../model'

export {
  computeDpopJwkThumbprint,
  connectDeviceVerificationCode,
  consumeWindowPairingFragment,
  createDpopProof,
  loadOrCreateDpopProofKey,
  normalizeDpopHtu,
  parsePairingInput,
  resetDpopKeyCacheForTest,
  sha256Base64Url,
  type DpopProofKey,
  type DpopPublicJwk,
  type ParsedPairingUrlFragment,
} from '../dpop'

export {
  getServerClockOffset,
  observeServerTime,
  recordServerClock,
  resetServerClocksForTest,
  toServerClock,
} from '../clock'

export {
  isListScrolling,
  resetScrollIdleForTest,
  setListScrolling,
  waitUntilScrollIdle,
} from '../scrollIdle'

export {
  classifyDirectAddress,
  isLocalLoopbackHost,
  isPrivateNetworkHost,
  isSharedAddressSpaceHost,
  isTailnetHost,
  joinBaseUrlPath,
  normalizeBaseUrl,
  toHttpOriginUrl,
  toWebSocketBaseUrl,
} from '../hostClassification'

export {
  EnvironmentAuthorizationService,
  fetchEnvironmentDescriptor,
  OAUTH_ACCESS_TOKEN_TYPE,
  OAUTH_BOOTSTRAP_TOKEN_TYPE,
  OAUTH_DPOP_RENEWAL_GRANT,
  OAUTH_TOKEN_EXCHANGE_GRANT,
  type CloudSessionIdentity,
} from '../authorization'
export { createMemoryCredentialVault, type CredentialVault, type StoredRelayDpopToken } from '../clientStore'

export {
  canRemoveRoute,
  connectionRouteAddress,
  connectionRouteId,
  connectionRouteKind,
  connectionRouteLabelText,
  connectionRoutes,
  credentialConnectionId,
  entryWithLabel,
  entryWithRoutes,
  findRouteToSameAddress,
  hasKivioLinkRoute,
  hasSavedDirectRoute,
  insertRoute,
  isDirectUploadConnection,
  isLearnedRoute,
  isPairedOverKivioLink,
  isRelayLearnedRoute,
  KIVIO_LINK_ROUTE_ID,
  mergeLearnedRoutes,
  pendingRouteOrder,
  removedWithKivioLink,
  ROUTE_KIND_RANK,
  routeHttpBaseUrl,
  routeKeepsItsHost,
  routeTlsFingerprint,
  routeWsBaseUrl,
  routesAfterRemoving,
  routesAfterSignOut,
  sendsTokenInClear,
  signsInThroughKivioLink,
  upsertRoute,
  usableRoutes,
  type ConnectionRouteKind,
} from '../routes'

export {
  buildCachedServerConfig,
  CLIENT_PING_FRAME,
  DEFAULT_PING_INTERVAL_MS,
  DEFAULT_PING_TIMEOUT_MS,
  DEFAULT_SOCKET_ACK_WINDOW,
  IdleOnlyClientPingController,
  isCachedServerConfig,
  openEnvironmentRpcSession,
  SlidingWindowAckTracker,
  type CachedServerConfig,
  type EnvironmentRpcSession,
  type ServerConfigCacheAdapter,
  type SessionHelloPayload,
  type WebSocketFactory,
  type WebSocketLike,
} from '../session'

export {
  connectOverRoutes,
  createConnectionDriver,
  preflightRoute,
  ROUTE_CHECK_HEAD_START_MS,
  ROUTE_CHECK_TIMEOUT_MS,
  type ConnectionDriver,
  type ConnectionDriverProgress,
  type EnvironmentConnectionLease,
  type RouteCheck,
  type RouteConnection,
  type RouteOrder,
  type RoutePreflight,
} from '../driver'

export {
  APPROVAL_PENDING_FAST_RETRIES,
  APPROVAL_PENDING_RETRY_DELAY_MS,
  BETTER_ROUTE_CHECK_INTERVAL_MS,
  BETTER_ROUTE_COOLDOWN_MS,
  EnvironmentSupervisor,
  RESUME_HOST_CHECK_EVERY_MS,
  RESUME_HOST_CHECKS,
  RESUME_REPLACEMENT_AFTER_MS,
  SILENT_ROUTE_BACKOFF_MAX_MS,
  SILENT_SOCKET_CHECK_AFTER_MS,
  type EnvironmentSupervisorOptions,
  type WakeupReason,
} from '../supervisor'

export {
  connectionDiagnosisText,
  presentConnectionDiagnosis,
  type ConnectionDiagnosis,
  type ConnectionDiagnosisHop,
  type ConnectionDiagnosisInput,
  type ConnectionHopResult,
  type RelayHealthHint,
} from '../diagnosis'

export {
  ConnectionDiagnosisPanel,
  type ConnectionDiagnosisPanelProps,
} from '../ConnectionDiagnosisPanel'

export {
  EnvironmentRegistry,
  getSharedEnvironmentRegistry,
  LOAD_BALANCING_PRESET_WEIGHTS,
  resetSharedEnvironmentRegistryForTest,
  weightPresetFromNumber,
  type EnvironmentRuntimeSnapshot,
  type LoadBalancingWeightPreset,
} from '../registry'

export {
  applyShellStreamEventsWithStatus,
  applyShellThreadPatch,
  isThreadConfirmedDeletedInShell,
  mergeShellSnapshotProjects,
  normalizeShellOlderSettled,
  normalizeShellProjectRow,
  normalizeShellResolvedChangeRow,
  normalizeShellSnapshot,
  normalizeShellStoredEvent,
  normalizeShellThreadRow,
  reuseUnchangedThreadShells,
  type ShellBotRow,
  type ShellDirtyAggregateChange,
  type ShellOlderSettledSummary,
  type ShellProjectRow,
  type ShellRepositoryIdentity,
  type ShellSetRow,
  type ShellSnapshot,
  type ShellStreamDeltaEvent,
  type ShellStreamItem,
  type ShellThreadPatch,
  type ShellThreadRow,
} from '../shellReducer'

export {
  CACHE_RESUME_MAX_AGE_MS,
  canResumeShellFromCache,
  createBrowserEnvironmentCacheStorage,
  createBrowserShellCacheStorage,
  deriveShellIdentity,
  EMPTY_SHELL_STATE,
  EnvironmentShellController,
  sameShellIdentity,
  shellCommandHistoryInvalidated,
  type EnvironmentAuxiliaryCacheStorage,
  type EnvironmentShellState,
  type EnvironmentShellStatus,
  type ShellCacheOrigin,
  type ShellCacheStorage,
  type ShellCommandDispatch,
  type ShellCommandHistory,
  type ShellOriginIdentity,
} from '../shellState'

export {
  resolveThreadOutboxDeliveryAction,
  shouldRetryThreadOutboxDelivery,
  THREAD_OUTBOX_MAX_RETRY_DELAY_MS,
  threadOutboxRetryDelayMs,
  ThreadOutboxStore,
  type ThreadFamilyReadState,
  type ThreadOutboxDeliveryAction,
  type ThreadOutboxEntry,
} from '../threadOutbox'

export {
  chooseLoadBalancedEnvironment,
  type LoadBalanceCandidate,
} from '../loadBalancing'

export {
  buildCrossMachineProjectGroups,
  canonicalizeGitRemoteUrl,
  deriveLogicalProjectKey,
  deriveRepositoryRelativePath,
  repositoryGroupingKeyOf,
  type GroupableEnvironmentProject,
  type LogicalProjectGroup,
  type ProjectGroupingMode,
} from '../projectGrouping'

export { useEnvironmentRuntimeSnapshot } from '../useEnvironmentRuntime'
export { preloadEditor } from '../editorPreload'
export { watchRemoteDirectories } from '../workspaceWatch'
export { botCommands, createBotOnEnvironment, invokeOnEnvironment, showDeviceNotification, transferBaseUrl } from '../targetedCommand'
export { useEnvironmentNavigation, installEnvironmentNavigation, openEnvironmentRoute, useEditorOwner, editorOwner } from '../navigation'

export {
  createRegistrySessionSource,
  installDesktopMultiEnvironmentBridge,
  resetSignedEnvironmentAssetCacheForTest,
  resolveSignedEnvironmentAssetUrl,
  SIGNED_ASSET_REFRESH_SKEW_MS,
} from '../activeEnvironmentBridge'

export {
  getPeerLinkAutoSyncSnapshot,
  hasHealthyFullAccessLink,
  isPeerEnvironmentSyncPaused,
  markPeerEnvironmentUnlinked,
  resetPeerLinkAutoSyncForAccountChange,
  resetPeerLinkAutoSyncForTest,
  selectValidPeerUrls,
  startPeerLinkAutoSync,
  syncPeerLinkForEnvironment,
  usePeerLinkAutoSyncStatuses,
  type PeerAutoSyncPhase,
  type PeerAutoSyncStatus,
  type PeerLinkAutoSyncOptions,
} from '../peerLinkAutoSync'
