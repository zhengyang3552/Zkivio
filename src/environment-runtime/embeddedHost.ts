import type { EnvironmentRegistry } from './registry'

// The desktop bridge captures IPC before installing view-dependent routing.
type NativeInvoke = (cmd: string, args: Record<string, unknown>) => Promise<unknown>
const embedded = new WeakMap<EnvironmentRegistry, NativeInvoke>()

export function bindEmbeddedHost(registry: EnvironmentRegistry, invoke: NativeInvoke) {
  embedded.set(registry, invoke)
  return () => { if (embedded.get(registry) === invoke) embedded.delete(registry) }
}

export async function invokeEmbedded<T>(
  registry: EnvironmentRegistry, cmd: string, args: Record<string, unknown> = {},
): Promise<T> {
  const invoke = embedded.get(registry)
  if (!invoke) throw new Error('Local host unavailable')
  return await invoke(cmd, args) as T
}
