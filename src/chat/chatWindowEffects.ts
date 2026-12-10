import { Effect, EffectState, type PhysicalSize } from '@tauri-apps/api/window'
import { api, type ChatWindowMaterial } from '../api/tauri'

export const CHAT_EFFECT_MAX_WIDTH = 3840
export const CHAT_EFFECT_MAX_HEIGHT = 2160

export type ChatEffectPlatform = 'macos' | 'windows' | 'linux'

/** tauri 的 set_effects 静默吞掉 apply_* 的失败（vibrancy/windows.rs 丢返回值），
 *  前端拿不到真话就会误判「材质已生效」而让外壳透明，于是透明窗口直接透出桌面和别的窗口。
 *  所以 Windows 走后端命令：它依次尝试 Acrylic → Mica，并返回**实际生效的材质**。 */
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
 *  Acrylic 失活后仍由 DWM 保持背后的实时模糊，所以失焦不该把侧栏的半透明 blur 收掉
 *  （那正是「切到别的窗口，侧栏模糊就没了」的成因）；Mica 失活会退回**实色**，这时必须
 *  让外壳恢复不透明，否则浅色 fallback 会从卡片缝里漏出来。 */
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

  // 失焦后的行为取决于用的是哪条材质：
  //
  // - `accent`（旧版 accent acrylic）是 DWM 的窗口合成属性，失焦**仍然保持模糊**，
  //   什么都不用做，直接让外壳继续透明。
  // - `acrylic` 是 Win11 的 DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW，
  //   `mica` 同理：系统背景在窗口失活时会被 DWM 整个换成实色，表现就是「切到别的窗口，
  //   整窗的透明和模糊一起没了」。这时主动撤掉材质：窗口本身是 transparent(true)，
  //   撤掉后仍然透出桌面（只是不糊），重新聚焦时下面会再上一次。
  //   返回 true 而不是 false——false 会让外壳退回实色，把透明彻底关掉。
  // - 没上过材质时保持原来的 fail-closed（返回 false），否则透明窗口会直接透出桌面。
  if (platform === 'windows' && !focused) {
    if (lastWindowsMaterial === 'accent') return true
    if (!lastWindowsMaterial) return false
    lastWindowsMaterial = ''
    await clearMaterial(window)
    return true
  }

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
