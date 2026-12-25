import { Effect, EffectState, type PhysicalSize } from '@tauri-apps/api/window'
import { api, type ChatWindowMaterial } from '../api/tauri'

export const CHAT_EFFECT_MAX_WIDTH = 3840
export const CHAT_EFFECT_MAX_HEIGHT = 2160

export type ChatEffectPlatform = 'macos' | 'windows' | 'linux'

/** tauri 的 set_effects 静默吞掉 apply_* 的失败（vibrancy/windows.rs 丢返回值），
 *  前端拿不到真话就会误判「材质已生效」而让外壳透明，于是透明窗口直接透出桌面和别的窗口。
 *  所以 Windows 走后端命令：它依次尝试 DWM 系统亚克力 → legacy accent → Mica，
 *  并返回**实际生效的材质**。 */
type ApplyMaterial = (dark: boolean) => Promise<ChatWindowMaterial>

type EffectWindow = {
  setEffects: (effects: {
    effects: Effect[]
    state?: EffectState
  }) => Promise<void>
  clearEffects: () => Promise<void>
}

export function chatWindowEffectEligible(
  platform: ChatEffectPlatform,
  enabled: boolean,
  size: Pick<PhysicalSize, 'width' | 'height'>,
): boolean {
  if (platform === 'linux' || !enabled) return false
  return size.width < CHAT_EFFECT_MAX_WIDTH || size.height < CHAT_EFFECT_MAX_HEIGHT
}

/** Windows 上最后一次真正上了的材质。
 *
 *  只用来决定「窗口失活时能不能继续保留透明外壳」：上过材质就有系统背景撑着，没上过就必须
 *  fail-closed 回实色，否则 transparent(true) 的窗口会直接透出生桌面。 */
let lastWindowsMaterial: ChatWindowMaterial = ''

/** 材质被清掉 / 窗口重建时重置缓存（也被单测用来隔离用例）。 */
export function resetChatWindowMaterialCache(): void {
  lastWindowsMaterial = ''
}

/**
 * 撤掉窗口材质。tauri 的 `clearEffects` 只清 DWM 系统背景，清不掉 accent policy ——
 * 不主动撤的话，从「亚克力」切到「纯透 / 不透明」后窗口仍然带着模糊。
 */
async function clearMaterial(window: EffectWindow): Promise<void> {
  await api.chatWindowClearMaterial().catch(() => {})
  await window.clearEffects().catch(() => {})
}

function normalizeMaterial(applied: unknown): ChatWindowMaterial {
  return applied === 'accent' || applied === 'acrylic' || applied === 'mica' ? applied : ''
}

export async function syncChatWindowEffect(
  window: EffectWindow,
  platform: ChatEffectPlatform,
  enabled: boolean,
  focused: boolean,
  size: Pick<PhysicalSize, 'width' | 'height'>,
  dark: boolean,
  applyMaterial: ApplyMaterial = api.chatWindowApplyMaterial,
): Promise<boolean> {
  if (platform === 'linux') return false
  if (!chatWindowEffectEligible(platform, enabled, size)) {
    lastWindowsMaterial = ''
    await clearMaterial(window)
    return false
  }

  // 系统材质在窗口失活时由 DWM 自己换成实色（Win11 所有应用都这样），前端不插手：
  // 主动 clear 会让 transparent(true) 的窗口退回裸桌面，切窗瞬间还会闪一下。
  // 唯一要处理的是「一次都没上过材质」—— 那时必须 fail-closed 回实色外壳。
  if (platform === 'windows' && !focused) return lastWindowsMaterial !== ''

  // 变体跟应用主题走（→ DWMWA_USE_IMMERSIVE_DARK_MODE）：裸材质跟**系统**主题，
  // 亮色系统下暗色应用会从卡片缝隙里透出一片白。
  if (platform === 'windows') {
    const applied = normalizeMaterial(await applyMaterial(dark).catch(() => ''))
    lastWindowsMaterial = applied
    if (!applied) await clearMaterial(window)
    return applied !== ''
  }

  try {
    // 材质常驻，焦点变化交给 AppKit 的 FollowsWindowActiveState 自己跟。
    // 别按 onFocusChanged 手动 clear/set —— 那是在切窗动画中途增删 NSVisualEffectView，
    // 台前调度下整窗重绘 + 实时模糊重算，肉眼可见掉帧。
    await window.setEffects({ effects: [Effect.Menu], state: EffectState.FollowsWindowActiveState })
    // 只改材质视图的外观；setTheme 会修改整个 NSApplication，干扰跟随系统主题。
    if (await api.chatWindowSetMaterialAppearance(dark)) return true
    await clearMaterial(window)
    return false
  } catch {
    await clearMaterial(window)
    return false
  }
}
