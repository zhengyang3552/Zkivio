import { Effect, EffectState } from '@tauri-apps/api/window'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api/tauri'

vi.mock('../api/tauri', () => ({ api: { chatWindowSetMaterialAppearance: vi.fn() } }))
beforeEach(() => vi.mocked(api.chatWindowSetMaterialAppearance).mockReset().mockResolvedValue(true))

import { chatWindowEffectEligible, resetChatWindowMaterialCache, syncChatWindowEffect } from './chatWindowEffects'

beforeEach(() => resetChatWindowMaterialCache())

function effectWindow() {
  return {
    setEffects: vi.fn().mockResolvedValue(undefined),
    clearEffects: vi.fn().mockResolvedValue(undefined),
  }
}

/** 后端 chat_window_apply_material 的替身：返回实际生效的材质，DWM 全拒绝时是空串。 */
const material = (applied: 'acrylic' | 'mica' | '') => vi.fn().mockResolvedValue(applied)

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

  it('uses the opaque CSS fallback while a Windows window is inactive', async () => {
    const window = effectWindow()
    const applyMaterial = material('acrylic')

    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, applyMaterial)).toBe(false)
    expect(applyMaterial).not.toHaveBeenCalled()
    // Keep the backdrop installed underneath the opaque shell. Clearing and rebuilding it
    // during every focus animation causes extra DWM work and leaves more race windows.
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

  // 失焦后的行为由材质决定：Acrylic 仍由 DWM 保持模糊，侧栏的半透明不该丢；
  // Mica 会退回实色，必须让外壳不透明，否则浅色 fallback 从缝里漏出来。
  it('keeps the acrylic shell while inactive and drops it for Mica', async () => {
    const window = effectWindow()
    const acrylic = material('acrylic')
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, acrylic)).toBe(true)
    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, acrylic)).toBe(true)
    // 失焦不该重新调 DWM（切窗动画中途改材质会闪），也不该 clear
    expect(acrylic).toHaveBeenCalledTimes(1)
    expect(window.clearEffects).not.toHaveBeenCalled()

    resetChatWindowMaterialCache()
    const mica = material('mica')
    expect(await syncChatWindowEffect(window, 'windows', true, true, { width: 1280, height: 800 }, true, mica)).toBe(true)
    expect(await syncChatWindowEffect(window, 'windows', true, false, { width: 1280, height: 800 }, true, mica)).toBe(false)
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
