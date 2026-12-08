import type { CSSProperties } from 'react'
import type { SidebarMode } from '../api/tauri'

/** 侧栏材质模式；`off` 保持不透明，其余四种都是「透出背后的图 / 桌面」的不同做法。 */
export const SIDEBAR_MODES: readonly SidebarMode[] = ['off', 'acrylic', 'transparent', 'translucent', 'blur']

export const DEFAULT_SIDEBAR_OPACITY = 60
export const DEFAULT_SIDEBAR_BLUR = 18
export const DEFAULT_SURFACE_OPACITY = 82

const MAX_SIDEBAR_BLUR = 40

/** settings.json 可手改、旧快照也可能没有该键：只认白名单里的值。 */
export function normalizeSidebarMode(value: unknown): SidebarMode {
  return typeof value === 'string' && (SIDEBAR_MODES as readonly string[]).includes(value)
    ? value as SidebarMode
    : 'off'
}

function clamp(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === 'number' && Number.isFinite(value) ? value : fallback
  return Math.min(max, Math.max(min, Math.round(num)))
}

/**
 * 背景图存在、但用户关了「侧栏显示背景」时，侧栏区域要退回不透明实色：
 * 否则图会从侧栏漏出来，那个开关就是空的。原生材质也一并不上——它透出的是桌面，不是这个开关要的实色面板。
 */
export function resolveSidebarMode(input: {
  mode: unknown
  showBackground?: boolean
  hasBackground: boolean
  /** 窗口本身能否透明：Windows / macOS 建窗时 transparent(true)，Linux 是 opaque 白底。 */
  windowTransparent?: boolean
}): SidebarMode {
  const mode = normalizeSidebarMode(input.mode)
  if (mode === 'off') return mode
  // 没有背景图、窗口又不透明（Linux）：背后什么都没有，纯透 / 半透 / 模糊只会把窗口的
  // 白色底透进来，暗色下是一条白带。此时退回实色面板，和设置页那句说明一致。
  if (!input.hasBackground && input.windowTransparent === false) return 'off'
  if (!input.hasBackground || input.showBackground !== false) return mode
  return 'off'
}

/**
 * 由界面自己合成的透明模式：外壳能不能透明只看这个，不依赖系统材质。
 * `acrylic` 不在此列 —— 它是不是真的透明由后端材质是否上了决定（Mica 失活会退回实色）。
 */
export function modeUsesCssTransparency(mode: SidebarMode): boolean {
  return mode === 'transparent' || mode === 'translucent' || mode === 'blur'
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
