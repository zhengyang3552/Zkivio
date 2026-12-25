import {
  useEffect,
  useRef,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  type RefObject,
} from 'react'
import { createPortal } from 'react-dom'
import {
  consumeEscapeConsumedFlag,
  consumeTopEscape,
  hasActiveEscapeOverlay,
  pushDialogEscape,
} from './escapeStack'

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not(:disabled)',
  'input:not(:disabled):not([type="hidden"])',
  'select:not(:disabled)',
  'textarea:not(:disabled)',
  '[tabindex]:not([tabindex="-1"])',
].join(', ')

function getFocusableElements(container: HTMLElement): HTMLElement[] {
  return Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) =>
      !el.hasAttribute('disabled') &&
      el.getAttribute('aria-hidden') !== 'true' &&
      !el.closest('[aria-hidden="true"]'),
  )
}

function isDialogBackdropEvent(event: MouseEvent<HTMLDialogElement>): boolean {
  if (event.target !== event.currentTarget) return false
  const rect = event.currentTarget.getBoundingClientRect()
  if (rect.width === 0 && rect.height === 0) return true
  return (
    event.clientX < rect.left ||
    event.clientX > rect.right ||
    event.clientY < rect.top ||
    event.clientY > rect.bottom
  )
}

export type ModalProps = {
  open?: boolean
  onClose: () => void
  className?: string
  role?: 'dialog' | 'alertdialog'
  ariaLabel?: string
  ariaLabelledBy?: string
  ariaDescribedBy?: string
  /** Whether clicking the modal backdrop closes the modal (default: true). */
  closeOnBackdropClick?: boolean
  /** Whether pressing Escape closes the modal (default: true). */
  closeOnEscape?: boolean
  /** Element ref to focus when the modal opens. */
  initialFocusRef?: RefObject<HTMLElement | null>
  /** CSS selector inside the modal to focus when the modal opens. */
  initialFocusSelector?: string
  /** Optional portal container; defaults to `document.body`. Pass `null` to render inline. */
  portalTarget?: Element | null
  onKeyDown?: (event: KeyboardEvent<HTMLDialogElement>) => void
  children: ReactNode
}

/**
 * Shared native `<dialog className="kv-modal">` wrapper.
 *
 * Provides Top Layer presentation, focus restoration, Tab focus trapping
 * (including in jsdom), backdrop click dismissal, and LIFO Escape stack
 * integration so inner `<Select>` menus or context menus close before the modal.
 */
export function Modal({
  open = true,
  onClose,
  className = '',
  role = 'dialog',
  ariaLabel,
  ariaLabelledBy,
  ariaDescribedBy,
  closeOnBackdropClick = true,
  closeOnEscape = true,
  initialFocusRef,
  initialFocusSelector,
  portalTarget,
  onKeyDown,
  children,
}: ModalProps) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const backdropDownRef = useRef(false)
  const openOrderRef = useRef(0)
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose
  const closeOnEscapeRef = useRef(closeOnEscape)
  closeOnEscapeRef.current = closeOnEscape

  useEffect(() => {
    if (!open) return
    const dialog = dialogRef.current
    if (!dialog) return

    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
    if (!dialog.open) {
      if (typeof dialog.showModal === 'function') dialog.showModal()
      else dialog.setAttribute('open', '')
    }

    const { order, dispose } = pushDialogEscape(() => {
      if (dialog.querySelector('[data-own-escape]')) return false
      if (closeOnEscapeRef.current) onCloseRef.current()
      return true
    })
    openOrderRef.current = order

    const target =
      initialFocusRef?.current ??
      (initialFocusSelector ? dialog.querySelector<HTMLElement>(initialFocusSelector) : null)
    if (target) {
      target.focus()
    } else if (!dialog.contains(document.activeElement)) {
      const first = getFocusableElements(dialog)[0]
      ;(first ?? dialog).focus()
    }

    return () => {
      dispose()
      if (dialog.open) {
        if (typeof dialog.close === 'function') dialog.close()
        else dialog.removeAttribute('open')
      }
      if (previous?.isConnected) previous.focus()
    }
  }, [open, initialFocusRef, initialFocusSelector])

  if (!open) return null

  const dialogEl = (
    <dialog
      ref={dialogRef}
      className={`kv kv-modal ${className}`.trim()}
      role={role}
      aria-modal="true"
      aria-label={ariaLabel}
      aria-labelledby={ariaLabelledBy}
      aria-describedby={ariaDescribedBy}
      tabIndex={-1}
      data-tauri-drag-region="false"
      onCancel={(event) => {
        event.preventDefault()
        if (consumeEscapeConsumedFlag()) return
        if (
          event.currentTarget.querySelector('[data-own-escape]') ||
          hasActiveEscapeOverlay(openOrderRef.current)
        ) {
          consumeTopEscape(openOrderRef.current)
          consumeEscapeConsumedFlag()
          return
        }
        if (closeOnEscapeRef.current) {
          onCloseRef.current()
        }
      }}
      onPointerDown={(event) => {
        backdropDownRef.current = closeOnBackdropClick && isDialogBackdropEvent(event)
      }}
      onMouseDown={(event) => {
        backdropDownRef.current = closeOnBackdropClick && isDialogBackdropEvent(event)
      }}
      onClick={(event) => {
        if (closeOnBackdropClick && backdropDownRef.current && isDialogBackdropEvent(event)) {
          onCloseRef.current()
        }
        backdropDownRef.current = false
      }}
      onKeyDown={(event) => {
        onKeyDown?.(event)
        if (event.defaultPrevented) return
        if (event.key === 'Tab') {
          const focusables = getFocusableElements(event.currentTarget)
          if (focusables.length === 0) {
            event.preventDefault()
            event.currentTarget.focus()
            return
          }
          const first = focusables[0]
          const last = focusables[focusables.length - 1]
          const active = document.activeElement
          if (event.shiftKey) {
            if (active === first || active === event.currentTarget || !event.currentTarget.contains(active)) {
              event.preventDefault()
              last.focus()
            }
          } else if (active === last || !event.currentTarget.contains(active)) {
            event.preventDefault()
            first.focus()
          }
        }
      }}
    >
      {children}
    </dialog>
  )

  if (portalTarget === null || typeof document === 'undefined') {
    return dialogEl
  }
  return createPortal(dialogEl, portalTarget ?? document.body)
}
