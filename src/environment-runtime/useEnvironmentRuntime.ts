import { useEffect, useSyncExternalStore } from 'react'
import {
  getSharedEnvironmentRegistry,
  type EnvironmentRegistry,
  type EnvironmentRuntimeSnapshot,
} from './registry'

export function useEnvironmentRuntimeSnapshot(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): EnvironmentRuntimeSnapshot {
  useEffect(() => {
    // The desktop/Web boot entry reports startup failures. A passive snapshot
    // subscription must not turn the same failure into an unhandled rejection.
    void registry.start().catch(() => {})
  }, [registry])
  return useSyncExternalStore(registry.subscribe, registry.getSnapshot, registry.getSnapshot)
}
