import type { CSSProperties } from 'react'
import type { SurfacePreset } from '../api/tauri'

/**
 * 效果模板：一套配置同时作用于**背景底色**与**侧栏**。
 * `off` = 不透明（图片被底色完全盖住），其余五个由界面合成，`acrylic` 额外用系统材质。
 * 侧栏是否参与由独立开关决定（见 `resolveSidebarPreset`）。
 */
export const SURFACE_PRESETS: readonly SurfacePreset[] = ['off', 'acrylic', 'transparent', 'translucent', 'blur', 'custom']

export const DEFAULT_SURFACE_PRESET: SurfacePreset = 'translucent'
export const DEFAULT_SURFACE_OPACITY = 82
export const DEFAULT_BLUR = 18
export const DEFAULT_SIDEBAR_OPACITY = 60
export const DEFAULT_SIDEBAR_BLUR = 18

const MAX_BLUR = 40

/**
 * 亚克力模板叠在系统材质上的那一层薄底（浅色 / 暗色）。
 *
 * 它跟侧栏是**同一档**（CSS 里 .chat-window-host--sb-acrylic 写的就是这两个数，逐字对应）：
 * 侧栏和正文区共用一个数字，滑块不参与，接缝两边永远一样深。
 *
 * 比早期那一版（暗 48 / 浅 72）薄：那时底下是 legacy accent acrylic，几乎不染色；现在底下是
 * Win11 自己的 DWM 亚克力（DWMSBT_TRANSIENTWINDOW），系统已经在后面压了一层不轻的底色，
 * 再叠 48% 就成了一眼看不出材质的深灰板。
 */
export const ACRYLIC_SURFACE_OPACITY = { light: 60, dark: 28 } as const

/** settings.json 可手改、旧快照也可能没有该键：只认白名单里的值。 */
export function normalizeSurfacePreset(value: unknown): SurfacePreset {
  return typeof value === 'string' && (SURFACE_PRESETS as readonly string[]).includes(value)
    ? value as SurfacePreset
    : DEFAULT_SURFACE_PRESET
}

function clamp(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === 'number' && Number.isFinite(value) ? value : fallback
  return Math.min(max, Math.max(min, Math.round(num)))
}

/**
 * 侧栏实际用的模板：开关关掉 → 不透明；否则跟背景同一套。
 * 没有背景图又遇上不能透明的窗口（Linux 建窗是 opaque 白底）时也退回不透明 ——
 * 那时透出来的只是窗口白底。
 */
export function resolveSidebarPreset(input: {
  transparent: boolean
  preset: unknown
  hasBackground: boolean
  /** 窗口本身能否透明：Windows / macOS 建窗时 transparent(true)，Linux 是 opaque 白底。 */
  windowTransparent?: boolean
}): SurfacePreset {
  if (!input.transparent) return 'off'
  const preset = normalizeSurfacePreset(input.preset)
  if (!input.hasBackground && input.windowTransparent === false) return 'off'
  return preset
}

/**
 * 由界面自己合成的透明模板：外壳能不能透明只看这个，不依赖系统材质。
 * `acrylic` 不在此列 —— 它是不是真的透明由后端材质是否上了决定（Mica 失活会退回实色）。
 */
export function presetUsesCssTransparency(preset: SurfacePreset): boolean {
  return preset === 'transparent' || preset === 'translucent' || preset === 'blur' || preset === 'custom'
}

export type SurfaceAppearanceInput = {
  /** 背景底色用的模板。 */
  preset: SurfacePreset
  /** 侧栏用的模板（开关关掉时是 `off`）。 */
  sidebarPreset: SurfacePreset
  /** 背景底色浓度 0–100（半透明 / 自定义·背景）。 */
  surfaceOpacity?: number
  /** 背景图与「模糊」模板共用的半径，自定义时是背景面板的半径。 */
  surfaceBlur?: number
  /** 自定义模板下侧栏面板的浓度 / 半径。 */
  sidebarOpacity?: number
  sidebarBlur?: number
  /** 当前明暗：亚克力的薄底按它取（见 ACRYLIC_SURFACE_OPACITY）。 */
  dark?: boolean
}

export type SurfaceHostModifiers = {
  /** 追加到 `.chat-window-host` 上的 class；带前导空格，方便直接拼字符串。 */
  className: string
  /** 底色浓度 / 两处半径，交给 chat-01-main.css 的变量。 */
  style: CSSProperties
}

export function surfaceHostModifiers(input: SurfaceAppearanceInput): SurfaceHostModifiers {
  // 亚克力的薄底跟侧栏同一档，不看滑块（滑块在设置页也不再出现）；
  // 其余模板听滑块。
  const scrim = input.preset === 'acrylic'
    ? (input.dark ? ACRYLIC_SURFACE_OPACITY.dark : ACRYLIC_SURFACE_OPACITY.light)
    : clamp(input.surfaceOpacity, 0, 100, DEFAULT_SURFACE_OPACITY)
  return {
    className: ` chat-window-host--sf-${input.preset} chat-window-host--sb-${input.sidebarPreset}`,
    style: {
      '--kv-surface-scrim': `${scrim}%`,
      '--kv-surface-blur': `${clamp(input.surfaceBlur, 0, MAX_BLUR, DEFAULT_BLUR)}px`,
      '--kv-sidebar-opacity': `${clamp(input.sidebarOpacity, 0, 100, DEFAULT_SIDEBAR_OPACITY)}%`,
      '--kv-sidebar-blur': `${clamp(input.sidebarBlur, 0, MAX_BLUR, DEFAULT_SIDEBAR_BLUR)}px`,
    } as CSSProperties,
  }
}
