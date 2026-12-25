import { entityInvokeFor } from '../../api/environmentIpc'
import type { EnvironmentView } from '../../api/environmentView'

export type TerminalAction = { id: string; name: string; command: string; workdir: string; originRevision: number }
export type TerminalInfo = { sessionId: string; name: string | null }
export type TerminalGroup = { sessionId: string; sessions: TerminalInfo[] }
type TerminalPage = { data: string; cursor: number; truncated: boolean; code: number | null }

// Even an event queued before navigation must keep the original owner.
export function terminalApi(owner: EnvironmentView, workdir: string, conversationId: string | null) {
  const invoke = entityInvokeFor(owner)
  return {
    open(action?: TerminalAction) {
      if (action && (action.workdir !== workdir || action.originRevision !== owner.revision)) {
        throw new DOMException('Project action belongs to another workspace', 'AbortError')
      }
      return invoke<TerminalGroup>('dock_terminal_create', {
        workdir, conversationId, cols: 96, rows: 28,
        action: action ? { id: action.id, name: action.name, command: action.command } : null,
      })
    },
    read: (sessionId: string, cursor: number) =>
      invoke<TerminalPage>('dock_terminal_read', { workdir, sessionId, cursor }),
    write: (sessionId: string, data: string) =>
      invoke<void>('dock_terminal_write', { workdir, sessionId, data }),
    resize: (sessionId: string, cols: number, rows: number) =>
      invoke<void>('dock_terminal_resize', { workdir, sessionId, cols, rows }),
    close: (sessionId: string) =>
      invoke<void>('dock_terminal_close', { workdir, sessionId }),
  }
}
