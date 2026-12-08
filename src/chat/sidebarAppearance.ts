import type { CSSProperties } from 'react'
import type { SidebarPreset } from '../api/tauri'

/**
 * 侧栏模板；「不透明」不再是一个模板，而是总开关关掉时的状态（`off`）。
 * `acrylic` 用系统材质，其余三个由界面自己合成，`custom` 是自定义面板。
 */
export const SIDEBAR_PRESETS: readonly SidebarPreset[] = ['acrylic', 'transparent', 'translucent', 'blur', 'custom']

export const DEFAULT_SIDEBAR_PRESET: SidebarPreset = 'translucent'
export const DEFAULT_SIDEBAR_OPACITY = 60
export const DEFAULT_SIDEBAR_BLUR = 18
export const DEFAULT_SURFACE_OPACITY = 82

const MAX_SIDEBAR_BLUR = 40

/** 落地到 DOM 的模式；`off` = 开关关着，侧栏走实色面板（背景图只在主区透出）。 */
export type SidebarMode = SidebarPreset | 'off'

/** settings.json 可手改、旧快照也可能没有该键：只认白名单里的值。 */
export function normalizeSidebarPreset(value: unknown): SidebarPreset {
  return typeof value === 'string' && (SIDEBAR_PRESETS as readonly string[]).includes(value)
    ? value as SidebarPreset
    : DEFAULT_SIDEBAR_PRESET
}

function clamp(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === 'number' && Number.isFinite(value) ? value : fallback
  return Math.min(max, Math.max(min, Math.round(num)))
}

/**
 * 总开关 + 模板 → 侧栏实际材质。两种情况下模板无意义，会退回实色：
 * 没背景图又遇上不能透明的窗口（Linux 建窗是 opaque 白底，透出来只是一层白），
 * 以及模板是亚克力但铺着背景图（图就在窗口里，磨砂透的是图不是桌面）。
 */
export function resolveSidebarMode(input: {
  transparent: boolean
  preset: unknown
  hasBackground: boolean
  /** 窗口本身能否透明：Windows / macOS 建窗时 transparent(true)，Linux 是 opaque 白底。 */
  windowTransparent?: boolean
}): SidebarMode {
  if (!input.transparent) return 'off'
  let preset = normalizeSidebarPreset(input.preset)
  if (preset === 'acrylic' && input.hasBackground) preset = 'translucent'
  if (!input.hasBackground && input.windowTransparent === false) return 'off'
  return preset
}

/**
 * 由界面自己合成的透明模板：外壳能不能透明只看这个，不依赖系统材质。
 * `acrylic` 不在此列 —— 它是不是真的透明由后端材质是否上了决定（Mica 失活会退回实色）。
 */
export function modeUsesCssTransparency(mode: SidebarMode): boolean {
  return mode === 'transparent' || mode === 'translucent' || mode === 'blur' || mode === 'custom'
}

export type SidebarAppearanceInput = {
  mode: SidebarMode
  opacity?: number
  blur?: number
  /** 背景图之上那层默认底色的浓度 0–100。 */
  surfaceOpacity?: number
}

export type SidebarHostModifiers = {
  /** 追加到 `.chat-window-host` 上的 class；带前导空格，方便直接拼字符串。 */
  className: string
  /** 侧栏浓度 / 模糊半径 / 主区默认底色浓度，交给 chat-01-main.css 的变量。 */
  style: CSSProperties
}

export function sidebarHostModifiers(input: SidebarAppearanceInput): SidebarHostModifiers {
  return {
    className: ` chat-window-host--sb-${input.mode}`,
    style: {
      '--kv-sidebar-opacity': `${clamp(input.opacity, 0, 100, DEFAULT_SIDEBAR_OPACITY)}%`,
      '--kv-sidebar-blur': `${clamp(input.blur, 0, MAX_SIDEBAR_BLUR, DEFAULT_SIDEBAR_BLUR)}px`,
      '--kv-surface-scrim': `${clamp(input.surfaceOpacity, 0, 100, DEFAULT_SURFACE_OPACITY)}%`,
    } as CSSProperties,
  }
}
