import { act, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  MOBILE_DRAWER_EDGE_PX,
  MOBILE_DRAWER_SWIPE_MIN_DX,
  useMobileSidebarDrawer,
  type UseMobileSidebarDrawerOptions,
} from './useMobileSidebarDrawer'

function dispatchTouch(
  type: 'touchstart' | 'touchend' | 'touchcancel',
  target: EventTarget,
  points: Array<{ clientX: number; clientY: number }>,
) {
  const event = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'touches', {
    value: type === 'touchstart' ? points : [],
    configurable: true,
  })
  Object.defineProperty(event, 'changedTouches', {
    value: points,
    configurable: true,
  })
  target.dispatchEvent(event)
}

function makeOptions(overrides: Partial<UseMobileSidebarDrawerOptions> = {}): UseMobileSidebarDrawerOptions {
  return {
    isMobileViewport: true,
    sidebarCollapsed: true,
    drawerDisabled: false,
    swipeDisabled: false,
    onOpen: vi.fn(),
    onClose: vi.fn(),
    ...overrides,
  }
}

afterEach(() => {
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

describe('useMobileSidebarDrawer', () => {
  it('computes drawer visibility from mobile viewport, collapsed, and disabled flags', () => {
    const { result, rerender } = renderHook(
      (props: UseMobileSidebarDrawerOptions) => useMobileSidebarDrawer(props),
      { initialProps: makeOptions({ isMobileViewport: true, sidebarCollapsed: false, drawerDisabled: false }) },
    )
    expect(result.current).toBe(true)

    // swipeDisabled only pauses gestures; an open drawer stays visible.
    rerender(makeOptions({ isMobileViewport: true, sidebarCollapsed: false, drawerDisabled: false, swipeDisabled: true }))
    expect(result.current).toBe(true)

    rerender(makeOptions({ isMobileViewport: false, sidebarCollapsed: false, drawerDisabled: false }))
    expect(result.current).toBe(false)

    rerender(makeOptions({ isMobileViewport: true, sidebarCollapsed: true, drawerDisabled: false }))
    expect(result.current).toBe(false)

    rerender(makeOptions({ isMobileViewport: true, sidebarCollapsed: false, drawerDisabled: true }))
    expect(result.current).toBe(false)
  })

  it('closes the visible drawer on Escape and ignores other keys or hidden state', () => {
    const onClose = vi.fn()
    const { rerender, unmount } = renderHook(
      (props: UseMobileSidebarDrawerOptions) => useMobileSidebarDrawer(props),
      { initialProps: makeOptions({ sidebarCollapsed: false, onClose }) },
    )

    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
    })
    expect(onClose).not.toHaveBeenCalled()

    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    })
    expect(onClose).toHaveBeenCalledTimes(1)

    rerender(makeOptions({ sidebarCollapsed: true, onClose }))
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    })
    expect(onClose).toHaveBeenCalledTimes(1)

    unmount()
  })

  it('opens the drawer on a valid left-edge rightward swipe and enforces edge, distance, and axis thresholds', () => {
    const onOpen = vi.fn()
    const onClose = vi.fn()
    renderHook(() => useMobileSidebarDrawer(makeOptions({ sidebarCollapsed: true, onOpen, onClose })))

    // Starting beyond the left edge (clientX = 27) must not open.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: MOBILE_DRAWER_EDGE_PX + 1, clientY: 120 }])
      dispatchTouch('touchend', document.body, [{ clientX: 140, clientY: 120 }])
    })
    expect(onOpen).not.toHaveBeenCalled()

    // Distance equal to the minimum threshold (dx = 56) does not trigger; must exceed 56.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 10, clientY: 120 }])
      dispatchTouch('touchend', document.body, [{ clientX: 10 + MOBILE_DRAWER_SWIPE_MIN_DX, clientY: 120 }])
    })
    expect(onOpen).not.toHaveBeenCalled()

    // Vertical-heavy diagonal swipe (|dx| <= |dy| * 1.5) must not open.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 10, clientY: 120 }])
      dispatchTouch('touchend', document.body, [{ clientX: 70, clientY: 160 }])
    })
    expect(onOpen).not.toHaveBeenCalled()

    // Exact left-edge boundary (clientX = 26) with dx = 57 opens the drawer.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: MOBILE_DRAWER_EDGE_PX, clientY: 120 }])
      dispatchTouch('touchend', document.body, [{ clientX: MOBILE_DRAWER_EDGE_PX + MOBILE_DRAWER_SWIPE_MIN_DX + 1, clientY: 130 }])
    })
    expect(onOpen).toHaveBeenCalledTimes(1)
    expect(onClose).not.toHaveBeenCalled()
  })

  it('closes an open drawer on a leftward swipe from anywhere on screen', () => {
    const onOpen = vi.fn()
    const onClose = vi.fn()
    renderHook(() => useMobileSidebarDrawer(makeOptions({ sidebarCollapsed: false, onOpen, onClose })))

    // Rightward swipe while already open is a no-op.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 20, clientY: 100 }])
      dispatchTouch('touchend', document.body, [{ clientX: 120, clientY: 100 }])
    })
    expect(onOpen).not.toHaveBeenCalled()
    expect(onClose).not.toHaveBeenCalled()

    // Short leftward swipe (dx = -56) does not close.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 200, clientY: 100 }])
      dispatchTouch('touchend', document.body, [{ clientX: 200 - MOBILE_DRAWER_SWIPE_MIN_DX, clientY: 100 }])
    })
    expect(onClose).not.toHaveBeenCalled()

    // Leftward swipe past threshold (dx = -57) closes even far from the left edge.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 200, clientY: 100 }])
      dispatchTouch('touchend', document.body, [{ clientX: 200 - (MOBILE_DRAWER_SWIPE_MIN_DX + 1), clientY: 110 }])
    })
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('aborts swipe tracking on touchcancel, multi-touch, ignored elements, and disabled states', () => {
    const onOpen = vi.fn()
    const onClose = vi.fn()
    const { rerender } = renderHook(
      (props: UseMobileSidebarDrawerOptions) => useMobileSidebarDrawer(props),
      { initialProps: makeOptions({ sidebarCollapsed: true, onOpen, onClose }) },
    )

    // touchcancel clears tracking.
    act(() => {
      dispatchTouch('touchstart', document.body, [{ clientX: 10, clientY: 100 }])
      dispatchTouch('touchcancel', document.body, [{ clientX: 40, clientY: 100 }])
      dispatchTouch('touchend', document.body, [{ clientX: 120, clientY: 100 }])
    })
    expect(onOpen).not.toHaveBeenCalled()

    // Multi-touch is ignored.
    act(() => {
      dispatchTouch('touchstart', document.body, [
        { clientX: 10, clientY: 100 },
        { clientX: 20, clientY: 110 },
      ])
      dispatchTouch('touchend', document.body, [{ clientX: 120, clientY: 100 }])
    })
    expect(onOpen).not.toHaveBeenCalled()

    // Swipes starting inside pre, table, input, textarea, or [data-swipe-ignore] are ignored.
    for (const html of [
      '<pre><code>x</code></pre>',
      '<table><tbody><tr><td>cell</td></tr></tbody></table>',
      '<input type="text" />',
      '<textarea></textarea>',
      '<div data-swipe-ignore="true"><span>inner</span></div>',
    ]) {
      document.body.innerHTML = html
      const leaf = document.body.querySelector('code, td, input, textarea, span')!
      act(() => {
        dispatchTouch('touchstart', leaf, [{ clientX: 10, clientY: 100 }])
        dispatchTouch('touchend', leaf, [{ clientX: 120, clientY: 100 }])
      })
    }
    expect(onOpen).not.toHaveBeenCalled()

    // Disabled by swipeDisabled, drawerDisabled, or desktop viewport.
    for (const overrides of [
      { swipeDisabled: true },
      { drawerDisabled: true },
      { isMobileViewport: false },
    ]) {
      rerender(makeOptions({ sidebarCollapsed: true, onOpen, onClose, ...overrides }))
      act(() => {
        dispatchTouch('touchstart', document.body, [{ clientX: 10, clientY: 100 }])
        dispatchTouch('touchend', document.body, [{ clientX: 120, clientY: 100 }])
      })
    }
    expect(onOpen).not.toHaveBeenCalled()
  })
})
