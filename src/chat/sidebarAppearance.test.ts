import { describe, expect, it } from 'vitest'
import {
  DEFAULT_SIDEBAR_BLUR,
  DEFAULT_SIDEBAR_OPACITY,
  DEFAULT_SIDEBAR_PRESET,
  DEFAULT_SURFACE_OPACITY,
  normalizeSidebarPreset,
  resolveSidebarMode,
  sidebarHostModifiers,
} from './sidebarAppearance'

describe('normalizeSidebarPreset', () => {
  it('只认白名单里的模板，其余（含旧版的 off / 布尔值）一律回落到默认模板', () => {
    expect(normalizeSidebarPreset('acrylic')).toBe('acrylic')
    expect(normalizeSidebarPreset('transparent')).toBe('transparent')
    expect(normalizeSidebarPreset('translucent')).toBe('translucent')
    expect(normalizeSidebarPreset('blur')).toBe('blur')
    expect(normalizeSidebarPreset('custom')).toBe('custom')
    expect(normalizeSidebarPreset('off')).toBe(DEFAULT_SIDEBAR_PRESET)
    expect(normalizeSidebarPreset('Blur')).toBe(DEFAULT_SIDEBAR_PRESET)
    expect(normalizeSidebarPreset(true)).toBe(DEFAULT_SIDEBAR_PRESET)
    expect(normalizeSidebarPreset(undefined)).toBe(DEFAULT_SIDEBAR_PRESET)
  })
})

describe('resolveSidebarMode', () => {
  it('总开关关着时一律实色，模板不参与', () => {
    for (const preset of ['acrylic', 'transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(resolveSidebarMode({ transparent: false, preset, hasBackground: true })).toBe('off')
      expect(resolveSidebarMode({ transparent: false, preset, hasBackground: false })).toBe('off')
    }
  })

  it('开关打开时按模板走（有图/没图都行）', () => {
    expect(resolveSidebarMode({ transparent: true, preset: 'transparent', hasBackground: true })).toBe('transparent')
    expect(resolveSidebarMode({ transparent: true, preset: 'custom', hasBackground: false })).toBe('custom')
    // 没图时亚克力是真正的系统材质。
    expect(resolveSidebarMode({ transparent: true, preset: 'acrylic', hasBackground: false })).toBe('acrylic')
  })

  it('有背景图时亚克力按半透明落地（图在窗口里，磨砂透不到桌面）', () => {
    expect(resolveSidebarMode({ transparent: true, preset: 'acrylic', hasBackground: true })).toBe('translucent')
  })

  it('没有背景图且窗口不能透明（Linux）时退回实色，避免透出窗口白底', () => {
    for (const preset of ['transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(resolveSidebarMode({ transparent: true, preset, hasBackground: false, windowTransparent: false })).toBe('off')
    }
    // 有背景图时窗口不透明也照样能透图。
    expect(resolveSidebarMode({ transparent: true, preset: 'custom', hasBackground: true, windowTransparent: false })).toBe('custom')
    // Windows / macOS 窗口本身透明，没图就透桌面。
    expect(resolveSidebarMode({ transparent: true, preset: 'transparent', hasBackground: false, windowTransparent: true })).toBe('transparent')
  })
})

describe('sidebarHostModifiers', () => {
  it('模式落到 class，浓度 / 模糊 / 底色浓度落到 CSS 变量并夹取范围', () => {
    const normal = sidebarHostModifiers({ mode: 'translucent', opacity: 40, blur: 12, surfaceOpacity: 70 })
    expect(normal.className).toBe(' chat-window-host--sb-translucent')
    expect(normal.style).toMatchObject({
      '--kv-sidebar-opacity': '40%',
      '--kv-sidebar-blur': '12px',
      '--kv-surface-scrim': '70%',
    })

    const clamped = sidebarHostModifiers({ mode: 'custom', opacity: 250, blur: -4, surfaceOpacity: Number.NaN })
    expect(clamped.className).toBe(' chat-window-host--sb-custom')
    expect(clamped.style).toMatchObject({
      '--kv-sidebar-opacity': '100%',
      '--kv-sidebar-blur': '0px',
      '--kv-surface-scrim': `${DEFAULT_SURFACE_OPACITY}%`,
    })

    const fallback = sidebarHostModifiers({ mode: 'off' })
    expect(fallback.className).toBe(' chat-window-host--sb-off')
    expect(fallback.style).toMatchObject({
      '--kv-sidebar-opacity': `${DEFAULT_SIDEBAR_OPACITY}%`,
      '--kv-sidebar-blur': `${DEFAULT_SIDEBAR_BLUR}px`,
    })
  })
})
