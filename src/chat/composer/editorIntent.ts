import { environmentView } from '../../api/environmentView'
import { preloadEditor } from '../../environment-runtime/public/index'

// Keep only the latest pointer/keyboard destination. A quick pass through
// the list, a touch scroll or a row removed by virtualization costs no RPC.
let intent: { button: HTMLButtonElement; timer: ReturnType<typeof setTimeout> } | undefined

export function editorIntent(id: string) {
  function cancel({ currentTarget }: { currentTarget: HTMLButtonElement }) {
    if (intent?.button !== currentTarget) return
    clearTimeout(intent.timer)
    intent = undefined
  }
  function schedule({ currentTarget: button }: { currentTarget: HTMLButtonElement }) {
    if (button.disabled || intent?.button === button) return
    clearTimeout(intent?.timer)
    const owner = environmentView()
    intent = { button, timer: setTimeout(() => {
      intent = undefined
      if (owner === environmentView() && button.isConnected && !button.disabled) preloadEditor(id)
    }, 120) }
  }
  return {
    onPointerEnter: (event: React.PointerEvent<HTMLButtonElement>) => {
      if (event.pointerType !== 'touch' && !event.buttons) schedule(event)
    },
    onPointerLeave: cancel,
    onFocus: schedule,
    onBlur: cancel,
  }
}
