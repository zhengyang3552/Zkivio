import { describe, expect, it } from 'vitest'
import {
  DEFAULT_BLUR,
  DEFAULT_SIDEBAR_OPACITY,
  DEFAULT_SURFACE_OPACITY,
  DEFAULT_SURFACE_PRESET,
  normalizeSurfacePreset,
  presetUsesCssTransparency,
  resolveSidebarPreset,
  surfaceHostModifiers,
} from './sidebarAppearance'

describe('normalizeSurfacePreset', () => {
  it('只认白名单里的模板，其余（含旧布尔值）一律回落到默认模板', () => {
    for (const preset of ['off', 'acrylic', 'transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(normalizeSurfacePreset(preset)).toBe(preset)
    }
    expect(normalizeSurfacePreset('glass')).toBe(DEFAULT_SURFACE_PRESET)
    expect(normalizeSurfacePreset('Blur')).toBe(DEFAULT_SURFACE_PRESET)
    expect(normalizeSurfacePreset(undefined)).toBe(DEFAULT_SURFACE_PRESET)
  })
})

describe('resolveSidebarPreset', () => {
  it('侧栏开关关着时一律不透明，模板只作用在背景上', () => {
    for (const preset of ['off', 'acrylic', 'transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(resolveSidebarPreset({ transparent: false, preset, hasBackground: true })).toBe('off')
      expect(resolveSidebarPreset({ transparent: false, preset, hasBackground: false })).toBe('off')
    }
  })

  it('开关打开时侧栏跟背景用同一个模板', () => {
    for (const preset of ['acrylic', 'transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(resolveSidebarPreset({ transparent: true, preset, hasBackground: true })).toBe(preset)
      expect(resolveSidebarPreset({ transparent: true, preset, hasBackground: false })).toBe(preset)
    }
  })

  it('没有背景图且窗口不能透明（Linux）时退回不透明，避免透出窗口白底', () => {
    for (const preset of ['transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(resolveSidebarPreset({ transparent: true, preset, hasBackground: false, windowTransparent: false })).toBe('off')
    }
    // 有背景图时窗口不透明也照样能透图；Windows / macOS 没图就透桌面。
    expect(resolveSidebarPreset({ transparent: true, preset: 'blur', hasBackground: true, windowTransparent: false })).toBe('blur')
    expect(resolveSidebarPreset({ transparent: true, preset: 'transparent', hasBackground: false, windowTransparent: true })).toBe('transparent')
  })
})

describe('presetUsesCssTransparency', () => {
  it('亚克力与不透明不吃 CSS 透明，其余四个由界面自己合成', () => {
    expect(presetUsesCssTransparency('off')).toBe(false)
    expect(presetUsesCssTransparency('acrylic')).toBe(false)
    for (const preset of ['transparent', 'translucent', 'blur', 'custom'] as const) {
      expect(presetUsesCssTransparency(preset)).toBe(true)
    }
  })
})

describe('surfaceHostModifiers', () => {
  it('背景与侧栏各落一个 class，浓度 / 两处半径落到 CSS 变量并夹取范围', () => {
    const normal = surfaceHostModifiers({
      preset: 'translucent', sidebarPreset: 'translucent',
      surfaceOpacity: 70, surfaceBlur: 12, sidebarOpacity: 40, sidebarBlur: 6,
    })
    expect(normal.className).toBe(' chat-window-host--sf-translucent chat-window-host--sb-translucent')
    expect(normal.style).toMatchObject({
      '--kv-surface-scrim': '70%',
      '--kv-surface-blur': '12px',
      '--kv-sidebar-opacity': '40%',
      '--kv-sidebar-blur': '6px',
    })

    const clamped = surfaceHostModifiers({
      preset: 'custom', sidebarPreset: 'off',
      surfaceOpacity: 250, surfaceBlur: -4, sidebarOpacity: Number.NaN, sidebarBlur: 200,
    })
    expect(clamped.className).toBe(' chat-window-host--sf-custom chat-window-host--sb-off')
    expect(clamped.style).toMatchObject({
      '--kv-surface-scrim': '100%',
      '--kv-surface-blur': '0px',
      '--kv-sidebar-opacity': `${DEFAULT_SIDEBAR_OPACITY}%`,
      '--kv-sidebar-blur': '40px',
    })

    const fallback = surfaceHostModifiers({ preset: 'off', sidebarPreset: 'off' })
    expect(fallback.style).toMatchObject({
      '--kv-surface-scrim': `${DEFAULT_SURFACE_OPACITY}%`,
      '--kv-surface-blur': `${DEFAULT_BLUR}px`,
    })
  })

  // 侧栏写死 48%（暗）/ 72%（浅），正文区如果另听滑块，拖到 0% 就是一边磨砂、一边生糊。
  // 现在正文区直接取侧栏那一档，不看滑块。
  it('亚克力的薄底取侧栏那一档，不跟滑块走', () => {
    const dark = surfaceHostModifiers({ preset: 'acrylic', sidebarPreset: 'acrylic', surfaceOpacity: 0, dark: true })
    expect(dark.style).toMatchObject({ '--kv-surface-scrim': '48%' })

    const light = surfaceHostModifiers({ preset: 'acrylic', sidebarPreset: 'acrylic', surfaceOpacity: 0, dark: false })
    expect(light.style).toMatchObject({ '--kv-surface-scrim': '72%' })

    const ignored = surfaceHostModifiers({ preset: 'acrylic', sidebarPreset: 'acrylic', surfaceOpacity: 90, dark: true })
    expect(ignored.style).toMatchObject({ '--kv-surface-scrim': '48%' })
  })
})
