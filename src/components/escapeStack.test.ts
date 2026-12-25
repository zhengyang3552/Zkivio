// @vitest-environment jsdom
import { fireEvent } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import {
  consumeTopEscape,
  hasActiveEscapeOverlay,
  markEscapeConsumed,
  pushDialogEscape,
  pushEscapeHandler,
  wasEscapeConsumed,
} from './escapeStack'

describe('escapeStack', () => {
  it('invokes handlers in LIFO order on Escape keydown and cleans up on dispose', () => {
    const order: string[] = []
    const popFirst = pushEscapeHandler(() => {
      order.push('first')
    })
    const popSecond = pushEscapeHandler(() => {
      order.push('second')
    })

    expect(hasActiveEscapeOverlay()).toBe(true)
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(order).toEqual(['second'])

    popSecond()
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(order).toEqual(['second', 'first'])

    popFirst()
    expect(hasActiveEscapeOverlay()).toBe(false)
    expect(consumeTopEscape()).toBe(false)
  })

  it('respects afterOrder so dialogs only detect overlays opened above them', () => {
    const outer = vi.fn()
    const popOuter = pushEscapeHandler(outer)
    const dialog = pushDialogEscape(vi.fn())

    expect(hasActiveEscapeOverlay()).toBe(true)
    expect(hasActiveEscapeOverlay(dialog.order)).toBe(false)

    const inner = vi.fn()
    const popInner = pushEscapeHandler(inner)
    expect(hasActiveEscapeOverlay(dialog.order)).toBe(true)
    expect(consumeTopEscape(dialog.order)).toBe(true)
    expect(inner).toHaveBeenCalledTimes(1)
    expect(outer).not.toHaveBeenCalled()

    popInner()
    dialog.dispose()
    popOuter()
  })

  it('resets wasEscapeConsumed on the next Escape keydown turn', () => {
    markEscapeConsumed()
    expect(wasEscapeConsumed()).toBe(true)

    fireEvent.keyDown(document, { key: 'Escape' })
    expect(wasEscapeConsumed()).toBe(false)
  })

  it('prevents lower overlays from firing behind a barrier dialog', () => {
    const lower = vi.fn()
    const popLower = pushEscapeHandler(lower)
    const barrier = pushDialogEscape(null)

    fireEvent.keyDown(document, { key: 'Escape' })
    expect(lower).not.toHaveBeenCalled()

    barrier.dispose()
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(lower).toHaveBeenCalledTimes(1)
    popLower()
  })
})
