import { describe, expect, it } from 'vitest'
import {
  DEFAULT_SIDEBAR_BLUR,
  DEFAULT_SIDEBAR_OPACITY,
  DEFAULT_SURFACE_OPACITY,
  normalizeSidebarMode,
  resolveSidebarMode,
  sidebarHostModifiers,
} from './sidebarAppearance'

describe('normalizeSidebarMode', () => {
  it('只认白名单里的值，其余（含旧布尔值）一律回落到 off', () => {
    expect(normalizeSidebarMode('acrylic')).toBe('acrylic')
    expect(normalizeSidebarMode('transparent')).toBe('transparent')
    expect(normalizeSidebarMode('translucent')).toBe('translucent')
    expect(normalizeSidebarMode('blur')).toBe('blur')
    expect(normalizeSidebarMode('off')).toBe('off')
    expect(normalizeSidebarMode('Blur')).toBe('off')
    expect(normalizeSidebarMode(true)).toBe('off')
    expect(normalizeSidebarMode(undefined)).toBe('off')
  })
})

describe('resolveSidebarMode', () => {
  it('没有背景图时按用户选的模式走', () => {
    expect(resolveSidebarMode({ mode: 'blur', showBackground: false, hasBackground: false })).toBe('blur')
  })

  it('有背景图但关了「侧栏显示背景」时退回实色（否则图会从侧栏漏出来）', () => {
    expect(resolveSidebarMode({ mode: 'acrylic', showBackground: false, hasBackground: true })).toBe('off')
    expect(resolveSidebarMode({ mode: 'transparent', showBackground: false, hasBackground: true })).toBe('off')
  })

  it('有背景图且允许显示时保留模式', () => {
    expect(resolveSidebarMode({ mode: 'translucent', showBackground: true, hasBackground: true })).toBe('translucent')
    // 旧设置没有这个键 = 允许显示。
    expect(resolveSidebarMode({ mode: 'blur', hasBackground: true })).toBe('blur')
  })

  it('没有背景图且窗口不能透明（Linux）时退回实色，避免透出窗口白底', () => {
    for (const mode of ['transparent', 'translucent', 'blur'] as const) {
      expect(resolveSidebarMode({ mode, hasBackground: false, windowTransparent: false })).toBe('off')
    }
    // 有背景图时窗口不透明也照样能透图。
    expect(resolveSidebarMode({ mode: 'blur', hasBackground: true, windowTransparent: false })).toBe('blur')
    // Windows / macOS 窗口本身透明，没图就透桌面。
    expect(resolveSidebarMode({ mode: 'transparent', hasBackground: false, windowTransparent: true })).toBe('transparent')
  })
})

describe('sidebarHostModifiers', () => {
  it('模式落成 class，浓度 / 模糊 / 主区底色落成 CSS 变量', () => {
    const { className, style } = sidebarHostModifiers({
      mode: 'translucent',
      opacity: 40,
      blur: 12,
      surfaceOpacity: 64,
    })
    expect(className.trim()).toBe('chat-window-host--sb-translucent')
    expect(style).toMatchObject({
      '--kv-sidebar-opacity': '40%',
      '--kv-sidebar-blur': '12px',
      '--kv-surface-scrim': '64%',
    })
  })

  it('缺失或越界的值被夹回合法范围，不把 CSS 变量写坏', () => {
    const { style } = sidebarHostModifiers({ mode: 'blur', opacity: 250, blur: 99, surfaceOpacity: -20 })
    expect(style).toMatchObject({
      '--kv-sidebar-opacity': '100%',
      '--kv-sidebar-blur': '40px',
      '--kv-surface-scrim': '0%',
    })
    const defaults = sidebarHostModifiers({ mode: 'off' }).style
    expect(defaults).toMatchObject({
      '--kv-sidebar-opacity': `${DEFAULT_SIDEBAR_OPACITY}%`,
      '--kv-sidebar-blur': `${DEFAULT_SIDEBAR_BLUR}px`,
      '--kv-surface-scrim': `${DEFAULT_SURFACE_OPACITY}%`,
    })
  })

  it('四舍五入到整数像素 / 百分比，滑块的浮点噪声不会进 CSS', () => {
    const { style } = sidebarHostModifiers({ mode: 'translucent', opacity: 33.6, blur: 7.4, surfaceOpacity: 81.9 })
    expect(style).toMatchObject({
      '--kv-sidebar-opacity': '34%',
      '--kv-sidebar-blur': '7px',
      '--kv-surface-scrim': '82%',
    })
  })
})
