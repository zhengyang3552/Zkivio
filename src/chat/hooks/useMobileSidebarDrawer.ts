import { useEffect } from 'react'

export const MOBILE_DRAWER_EDGE_PX = 26
export const MOBILE_DRAWER_SWIPE_MIN_DX = 56
export const MOBILE_DRAWER_SWIPE_AXIS_RATIO = 1.5

export interface UseMobileSidebarDrawerOptions {
  isMobileViewport: boolean
  sidebarCollapsed: boolean
  /** 处于设置页或引导页时禁用移动端抽屉显示与边缘滑动手势。 */
  drawerDisabled: boolean
  /** 右侧 Dock 展开或图片查看器激活时暂停边缘滑动手势。 */
  swipeDisabled: boolean
  onOpen: () => void
  onClose: () => void
}

/**
 * 移动端侧栏抽屉交互生命周期：
 * - 计算抽屉当前是否可见；
 * - 可见时监听 `Escape` 键关闭；
 * - 在移动端且未被禁用时监听左边缘右滑打开 / 抽屉打开时左滑关闭手势。
 */
export function useMobileSidebarDrawer({
  isMobileViewport,
  sidebarCollapsed,
  drawerDisabled,
  swipeDisabled,
  onOpen,
  onClose,
}: UseMobileSidebarDrawerOptions): boolean {
  const mobileDrawerVisible = isMobileViewport && !sidebarCollapsed && !drawerDisabled

  useEffect(() => {
    if (!mobileDrawerVisible) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [mobileDrawerVisible, onClose])

  useEffect(() => {
    if (!isMobileViewport || drawerDisabled || swipeDisabled) {
      return
    }
    let startX = 0
    let startY = 0
    let tracking = false
    const onTouchStart = (event: TouchEvent) => {
      if (event.touches.length !== 1) {
        tracking = false
        return
      }
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest('pre, table, input, textarea, [data-swipe-ignore]')) {
        tracking = false
        return
      }
      const touch = event.touches[0]
      if (!touch) return
      if (!mobileDrawerVisible && touch.clientX > MOBILE_DRAWER_EDGE_PX) {
        tracking = false
        return
      }
      startX = touch.clientX
      startY = touch.clientY
      tracking = true
    }
    const onTouchEnd = (event: TouchEvent) => {
      if (!tracking) return
      tracking = false
      const touch = event.changedTouches[0]
      if (!touch) return
      const dx = touch.clientX - startX
      const dy = touch.clientY - startY
      if (Math.abs(dx) < MOBILE_DRAWER_SWIPE_MIN_DX || Math.abs(dx) <= Math.abs(dy) * MOBILE_DRAWER_SWIPE_AXIS_RATIO) {
        return
      }
      if (!mobileDrawerVisible && dx > MOBILE_DRAWER_SWIPE_MIN_DX) {
        onOpen()
      } else if (mobileDrawerVisible && dx < -MOBILE_DRAWER_SWIPE_MIN_DX) {
        onClose()
      }
    }
    const onTouchCancel = () => {
      tracking = false
    }
    window.addEventListener('touchstart', onTouchStart, { passive: true })
    window.addEventListener('touchend', onTouchEnd, { passive: true })
    window.addEventListener('touchcancel', onTouchCancel, { passive: true })
    return () => {
      window.removeEventListener('touchstart', onTouchStart)
      window.removeEventListener('touchend', onTouchEnd)
      window.removeEventListener('touchcancel', onTouchCancel)
    }
  }, [drawerDisabled, isMobileViewport, mobileDrawerVisible, onClose, onOpen, swipeDisabled])

  return mobileDrawerVisible
}
