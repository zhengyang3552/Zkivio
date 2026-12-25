/**
 * Module-level LIFO Escape Stack for transient overlays (menus, listboxes,
 * context menus, popovers, non-dialog modals) and native `<dialog>` layers.
 *
 * Every Escape keypress closes ONLY the topmost active layer:
 * - Overlays pushed via `pushEscapeHandler` run in LIFO order.
 * - Native `<dialog>` modals call `pushDialogEscape` and inspect
 *   `hasActiveEscapeOverlay(order)` / `wasEscapeConsumed()` in `onCancel` so
 *   pressing Escape while an inner `<Select>` or context menu is open closes
 *   only the inner overlay.
 */

export type EscapeHandler = () => boolean | void

export type EscapeHandlerOptions = {
  /**
   * Optional predicate evaluated before invoking the handler. Returning `false`
   * skips this entry and lets lower layers (or a native `<dialog>`) handle Escape.
   */
  canHandle?: () => boolean
}

type StackEntry = {
  id: number
  order: number
  kind: 'overlay' | 'dialog'
  handler: EscapeHandler | null
  canHandle?: () => boolean
}

let nextId = 1
let nextOrder = 1
const stack: StackEntry[] = []
let bubbleAttached = false
let captureAttached = false
let escapeConsumedInTurn = false
let resetConsumedToken = 0

function clearConsumedFlagSoon() {
  const token = ++resetConsumedToken
  queueMicrotask(() => {
    if (resetConsumedToken !== token) return
    escapeConsumedInTurn = false
    syncListeners()
  })
}

function handleKeyDownCapture(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    escapeConsumedInTurn = false
  }
}

function handleKeyDownBubble(event: KeyboardEvent) {
  if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing) return
  if (consumeTopEscape()) {
    event.preventDefault()
    event.stopPropagation()
  }
}

function syncListeners() {
  if (typeof document === 'undefined') return
  const needBubble = stack.length > 0
  const needCapture = needBubble || escapeConsumedInTurn

  if (needCapture && !captureAttached) {
    document.addEventListener('keydown', handleKeyDownCapture, true)
    captureAttached = true
  } else if (!needCapture && captureAttached) {
    document.removeEventListener('keydown', handleKeyDownCapture, true)
    captureAttached = false
  }

  if (needBubble && !bubbleAttached) {
    document.addEventListener('keydown', handleKeyDownBubble, false)
    bubbleAttached = true
  } else if (!needBubble && bubbleAttached) {
    document.removeEventListener('keydown', handleKeyDownBubble, false)
    bubbleAttached = false
  }
}

/**
 * Mark that an inner overlay already consumed the current Escape keydown turn.
 * Prevents a host `<dialog>` `onCancel` fired by the same keypress from also
 * closing the dialog.
 */
export function markEscapeConsumed(): void {
  escapeConsumedInTurn = true
  syncListeners()
  clearConsumedFlagSoon()
}

/** Whether an overlay already consumed Escape during the current keydown turn. */
export function wasEscapeConsumed(): boolean {
  return escapeConsumedInTurn
}

/**
 * Consume and clear the current-turn Escape flag. Called by a host `<dialog>`
 * `onCancel` after suppressing a duplicate cancel from the same Escape keypress.
 */
export function consumeEscapeConsumedFlag(): boolean {
  if (!escapeConsumedInTurn) return false
  escapeConsumedInTurn = false
  syncListeners()
  return true
}

/**
 * Push a transient overlay handler onto the LIFO Escape stack.
 * Returns an idempotent disposer that removes this entry.
 */
export function pushEscapeHandler(
  handler: EscapeHandler,
  options?: EscapeHandlerOptions,
): () => void {
  const entry: StackEntry = {
    id: nextId++,
    order: nextOrder++,
    kind: 'overlay',
    handler,
    canHandle: options?.canHandle,
  }
  stack.push(entry)
  syncListeners()
  return () => {
    const idx = stack.indexOf(entry)
    if (idx !== -1) stack.splice(idx, 1)
    syncListeners()
  }
}

/**
 * Register a native `<dialog>` layer on the LIFO Escape stack.
 * Pass `handler = null` for a barrier-only dialog (such as `AppDialog` which
 * closes strictly via its own `onCancel`) so lower overlays never close behind it.
 */
export function pushDialogEscape(
  handler: EscapeHandler | null,
  options?: EscapeHandlerOptions,
): { order: number; dispose: () => void } {
  const entry: StackEntry = {
    id: nextId++,
    order: nextOrder++,
    kind: 'dialog',
    handler,
    canHandle: options?.canHandle,
  }
  stack.push(entry)
  syncListeners()
  return {
    order: entry.order,
    dispose: () => {
      const idx = stack.indexOf(entry)
      if (idx !== -1) stack.splice(idx, 1)
      syncListeners()
    },
  }
}

/**
 * Returns `true` when at least one eligible overlay handler is active on the
 * stack. When `afterOrder` is supplied (from `pushDialogEscape().order`), only
 * overlays opened *after* that dialog are considered.
 */
export function hasActiveEscapeOverlay(afterOrder?: number): boolean {
  for (let i = stack.length - 1; i >= 0; i--) {
    const entry = stack[i]
    if (afterOrder !== undefined && entry.order <= afterOrder) break
    if (entry.kind !== 'overlay') continue
    if (entry.canHandle && !entry.canHandle()) continue
    return true
  }
  return false
}

/**
 * Invoke the topmost eligible Escape handler in LIFO order.
 * Returns `true` if a handler consumed Escape.
 */
export function consumeTopEscape(afterOrder?: number): boolean {
  for (let i = stack.length - 1; i >= 0; i--) {
    const entry = stack[i]
    if (afterOrder !== undefined && entry.order <= afterOrder) break
    if (entry.canHandle && !entry.canHandle()) continue
    if (entry.kind === 'dialog') {
      if (afterOrder !== undefined) return false
      if (!entry.handler) return false
      const result = entry.handler()
      if (result === false) continue
      markEscapeConsumed()
      return true
    }
    if (!entry.handler) continue
    const result = entry.handler()
    if (result === false) continue
    markEscapeConsumed()
    return true
  }
  return false
}
