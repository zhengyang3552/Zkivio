import { Effect, EffectState } from '@tauri-apps/api/window'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api/tauri'

vi.mock('../api/tauri', () => ({
  api: {
    chatWindowSetMaterialAppearance: vi.fn(),
    chatWindowClearMaterial: vi.fn(),
  },
}))
beforeEach(() => {
  vi.mocked(api.chatWindowSetMaterialAppearance).mockReset().mockResolvedValue(true)
  vi.mocked(api.chatWindowClearMaterial).mockReset().mockResolvedValue(true)
})

import { chatWindowEffectEligible, resetChatWindowMaterialCache, syncChatWindowEffect } from './chatWindowEffects'

beforeEach(() => resetChatWindowMaterialCache())

function effectWindow() {
  return {
    setEffects: vi.fn().mockResolvedValue(undefined),
    clearEffects: vi.fn().mockResolvedValue(undefined),
  }
}

/** 后端 chat_window_apply_material 的替身：返回实际生效的材质，DWM 全拒绝时是空串。 */
const material = (applied: 'accent' | 'acrylic' | 'mica' | '') => vi.fn().mockResolvedValue(applied)

describe('chat window native effects', () => {
  it('uses the physical resize payload with an inclusive two-axis 4K cutoff', () => {
    expect(chatWindowEffectEligible('windows', true, { width: 3840, height: 2160 })).toBe(false)
    expect(chatWindowEffectEligible('windows', true, { width: 3840, height: 2159 })).toBe(true)
    expect(chatWindowEffectEligible('windows', true, { width: 3839, height: 2160 })).toBe(true)
  })

  it.each([true, false])('matches macOS material to app dark=%s while inactive', async dark => {
    const window = effectWindow()
    expect(await syncChatWindowEffect(window, 'macos', true, false, { width: 1280, height: 800 }, dark)).toBe(true)
    expect(api.chatWindowSetMaterialAppearance).toHaveBeenCalledWith(dark)
    expect(window.setEffects.mock.invocationCallOrder[0]).toBeLessThan(vi.mocked(api.chatWindowSetMaterialAppearance).mock.invocationCallOrder[0])
    expect(window.setEffects).toHaveBeenCalledWith({
      effects: [Effect.Menu],
      state: EffectState.FollowsWindowActiveState,
    })
    // 焦点交给 FollowsWindowActiveState：失焦不得 clear，否则切窗动画中途拆装
    // NSVisualEffectView，台前调度下肉眼掉帧。
    expect(window.clearEffects).not.toHaveBeenCalled()
  })

  it('keeps the opaque fallback when macOS appearance cannot be synchronized', async () => {
    const window = effectWindow()
    vi.mocked(api.chatWindowSetMaterialAppearance).mockResolvedValue(false)
    expect(await syncChatWindowEffect(window, 'macos', true, true, { width: 1280, height: 800 }, true)).toBe(false)
    expect(window.clearEffects).toHaveBeenCalledTimes(1)
  })

  it('clears the macOS effect when applying it throws', async () => {
    const window = effectWindow()
    window.setEffects.mockRejectedValue(new Error('unsupported'))
    expect(await syncChatWindowEffect(window, 'macos', true, true, { width: 1280, height: 800 }, true)).toBe(false)
    expect(window.clearEffects).toHaveBeenCalledTimes(1)
  })

  it('applies the Windows backdrop through the backend command', async () => {
    const window = effectWindow()
    const applyMaterial = material('acrylic')
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(applyMaterial).toHaveBeenCalledWith(true)
    // setEffects 不能用：tauri 会吞掉 apply_* 的失败，Win10 上也 resolve。
    expect(window.setEffects).not.toHaveBeenCalled()
    expect(window.clearEffects).not.toHaveBeenCalled()
  })

  // 裸材质跟系统主题：亮色系统 + 暗色应用会从卡片缝里透出白条，所以必须显式选变体。
  it('picks the Mica variant from the app theme, not the system theme', async () => {
    const applyMaterial = material('acrylic')
    await syncChatWindowEffect(effectWindow(), 'windows', true, true, { width: 1280, height: 800 }, false, applyMaterial)
    expect(applyMaterial).toHaveBeenCalledWith(false)
  })

  it('uses the opaque CSS fallback while a Windows window is inactive and nothing was applied yet', async () => {
    const window = effectWindow()
    const applyMaterial = material('acrylic')

    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, applyMaterial)).toBe(false)
    expect(applyMaterial).not.toHaveBeenCalled()
    // 没上过材质就没有系统背景可以撤；这时必须 fail-closed 回实色外壳，否则透明窗口直接透出桌面。
    expect(window.clearEffects).not.toHaveBeenCalled()
  })

  it('clears effects when disabled or unsupported', async () => {
    const disabledWindow = effectWindow()
    const applyMaterial = material('acrylic')
    expect(await syncChatWindowEffect(disabledWindow, 'windows', false, true, { width: 1280, height: 800 }, true, applyMaterial)).toBe(false)
    expect(applyMaterial).not.toHaveBeenCalled()
    expect(disabledWindow.clearEffects).toHaveBeenCalledTimes(1)

    const linuxWindow = effectWindow()
    expect(await syncChatWindowEffect(linuxWindow, 'linux', true, true, { width: 1280, height: 800 }, true)).toBe(false)
    expect(linuxWindow.setEffects).not.toHaveBeenCalled()
    expect(linuxWindow.clearEffects).not.toHaveBeenCalled()
  })

  // accent acrylic 是窗口自己的合成属性：失焦后模糊不变，什么都不用做，更不能 clear。
  it('keeps the accent acrylic backdrop while inactive', async () => {
    const window = effectWindow()
    const applyMaterial = material('accent')
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(applyMaterial).toHaveBeenCalledTimes(1)
    expect(window.clearEffects).not.toHaveBeenCalled()
    expect(api.chatWindowClearMaterial).not.toHaveBeenCalled()
  })

  // Win11 的系统材质（DWMWA_SYSTEMBACKDROP_TYPE）在窗口失活时会被 DWM 换成实色 ——
  // 用户看到的就是「切到别的窗口，整窗的透明没了」。失焦时主动撤掉材质，窗口本身是
  // transparent(true)，撤掉后仍然透出桌面；回到前台再上一次。
  it.each(['acrylic', 'mica'] as const)('drops the %s backdrop while inactive so the window stays see-through', async applied => {
    const window = effectWindow()
    const applyMaterial = material(applied)
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(applyMaterial).toHaveBeenCalledTimes(1)
    expect(window.clearEffects).toHaveBeenCalledTimes(1)

    // 回到前台重新上材质（缓存已在失焦时清掉，这里必须再调一次后端）。
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, applyMaterial)).toBe(true)
    expect(applyMaterial).toHaveBeenCalledTimes(2)
  })

  // 材质被 DWM 拒绝 → 后端返回空串 → 外壳必须回到不透明，否则透明窗口透出桌面。
  it('falls back to the opaque shell when the backdrop did not apply', async () => {
    const window = effectWindow()
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, material(''))).toBe(false)
    expect(window.clearEffects).toHaveBeenCalledTimes(1)

    const rejected = effectWindow()
    const failing = vi.fn().mockRejectedValue(new Error('ipc failed'))
    expect(await syncChatWindowEffect(rejected, 'windows', true, true, { width: 1280, height: 800 }, true, failing)).toBe(false)
    expect(rejected.clearEffects).toHaveBeenCalledTimes(1)
  })
})
