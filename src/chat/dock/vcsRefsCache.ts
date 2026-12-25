// Bounded IndexedDB warm cache for Git branch/remote refs (`vcs-refs` store).
// Branch pickers hydrate immediately from memory or IndexedDB while live `dockApi.gitBranches`
// refreshes in the background. Any branch/ref-mutating Git action invalidates all cached refs
// for the affected environment (covering linked worktrees under distinct cwd keys).
import type { GitBranchesResult } from '../../api/dockContracts'
import { environmentView } from '../../api/environmentView'
import {
  createBrowserEnvironmentCacheStorage,
  type EnvironmentAuxiliaryCacheStorage,
} from '../../environment-runtime/public/index'

let defaultStorage: EnvironmentAuxiliaryCacheStorage | null = null
let activeStorage: EnvironmentAuxiliaryCacheStorage | null = null

function getActiveStorage(): EnvironmentAuxiliaryCacheStorage {
  if (activeStorage) return activeStorage
  if (!defaultStorage) {
    defaultStorage = createBrowserEnvironmentCacheStorage()
  }
  return defaultStorage
}

const memory = new Map<string, GitBranchesResult>()
const keysByEnvironment = new Map<string, Set<string>>()
const envGenerations = new Map<string, number>()
let resetGeneration = 0

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function isGitBranchesResult(value: unknown): value is GitBranchesResult {
  if (!isRecord(value)) return false
  if (typeof value.defaultBranch !== 'string') return false
  if (!Array.isArray(value.branches) || !Array.isArray(value.remotes) || !Array.isArray(value.remoteBranches)) {
    return false
  }
  for (const remote of value.remotes) {
    if (typeof remote !== 'string') return false
  }
  for (const branch of value.branches) {
    if (
      !isRecord(branch) ||
      typeof branch.name !== 'string' ||
      typeof branch.current !== 'boolean' ||
      (branch.upstream !== null && typeof branch.upstream !== 'string') ||
      typeof branch.ahead !== 'number' ||
      !Number.isFinite(branch.ahead) ||
      typeof branch.behind !== 'number' ||
      !Number.isFinite(branch.behind)
    ) {
      return false
    }
  }
  for (const remoteBranch of value.remoteBranches) {
    if (
      !isRecord(remoteBranch) ||
      typeof remoteBranch.name !== 'string' ||
      typeof remoteBranch.remote !== 'string'
    ) {
      return false
    }
  }
  return true
}

function memoryKey(environmentId: string, workdir: string): string {
  return JSON.stringify([environmentId, workdir])
}

function setMemoryEntry(environmentId: string, workdir: string, refs: GitBranchesResult): void {
  const key = memoryKey(environmentId, workdir)
  memory.set(key, refs)
  let keys = keysByEnvironment.get(environmentId)
  if (!keys) {
    keys = new Set()
    keysByEnvironment.set(environmentId, keys)
  }
  keys.add(key)
}

function clearMemoryForEnvironment(environmentId: string): void {
  const keys = keysByEnvironment.get(environmentId)
  if (!keys) return
  for (const key of keys) memory.delete(key)
  keysByEnvironment.delete(environmentId)
}

export function getVcsRefsGeneration(environmentId = environmentView().environmentId): number {
  return envGenerations.get(environmentId) ?? 0
}

export function readCachedVcsRefs(
  workdir: string,
  environmentId = environmentView().environmentId,
): GitBranchesResult | null {
  if (!workdir) return null
  return memory.get(memoryKey(environmentId, workdir)) ?? null
}

export async function loadCachedVcsRefs(
  workdir: string,
  environmentId = environmentView().environmentId,
): Promise<GitBranchesResult | null> {
  if (!workdir) return null
  const key = memoryKey(environmentId, workdir)
  const syncHit = memory.get(key)
  if (syncHit) return syncHit

  const expectedGen = getVcsRefsGeneration(environmentId)
  const expectedReset = resetGeneration
  let cached: GitBranchesResult | null = null
  try {
    cached = await getActiveStorage().loadVcsRefs<GitBranchesResult>(
      environmentId,
      workdir,
      isGitBranchesResult,
    )
  } catch {
    return null
  }

  if (!cached || expectedReset !== resetGeneration || expectedGen !== getVcsRefsGeneration(environmentId)) {
    return null
  }
  // Never overwrite a newer live value that landed in memory while IndexedDB was reading.
  const newer = memory.get(key)
  if (newer) return newer
  setMemoryEntry(environmentId, workdir, cached)
  return cached
}

export async function saveCachedVcsRefs(
  workdir: string,
  refs: GitBranchesResult,
  options?: { readonly environmentId?: string; readonly expectedGeneration?: number },
): Promise<boolean> {
  if (!workdir) return false
  const environmentId = options?.environmentId ?? environmentView().environmentId
  if (
    options?.expectedGeneration !== undefined &&
    options.expectedGeneration !== getVcsRefsGeneration(environmentId)
  ) {
    return false
  }
  setMemoryEntry(environmentId, workdir, refs)
  try {
    return await getActiveStorage().saveVcsRefs(environmentId, workdir, refs)
  } catch {
    return false
  }
}

/**
 * Invalidates all cached VCS refs for an environment (both in-memory and IndexedDB)
 * after any branch/ref-mutating Git action succeeds.
 */
export async function invalidateVcsRefs(
  environmentId = environmentView().environmentId,
): Promise<void> {
  envGenerations.set(environmentId, getVcsRefsGeneration(environmentId) + 1)
  clearMemoryForEnvironment(environmentId)
  try {
    await getActiveStorage().clearVcsRefs(environmentId)
  } catch {
    // Unavailable storage must not break Git mutations.
  }
}

/** Test-only helper to inject a mock auxiliary cache storage. */
export function setVcsRefsCacheStorageForTests(
  storage: EnvironmentAuxiliaryCacheStorage | null,
): void {
  activeStorage = storage
}

/** Test-only helper to clear memory cache (and optionally persisted store). */
export function resetVcsRefsCache({
  keepStorage = false,
  environmentId,
}: {
  readonly keepStorage?: boolean
  readonly environmentId?: string
} = {}): void {
  resetGeneration += 1
  if (environmentId !== undefined) {
    envGenerations.delete(environmentId)
    clearMemoryForEnvironment(environmentId)
    if (!keepStorage) void getActiveStorage().clearVcsRefs(environmentId).catch(() => {})
    return
  }
  const trackedEnvs = [...new Set([...keysByEnvironment.keys(), ...envGenerations.keys(), environmentView().environmentId])]
  memory.clear()
  keysByEnvironment.clear()
  envGenerations.clear()
  if (!keepStorage) {
    for (const envId of trackedEnvs) {
      void getActiveStorage().clearVcsRefs(envId).catch(() => {})
    }
  }
}
