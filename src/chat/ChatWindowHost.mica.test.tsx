import { act, render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// 注意：jsdom 里跑不了真 DWM，这里测的是 React 状态流转 —— 透明外壳那个 class 有没有被
// 无谓地撤掉 / 被过期的焦点快照盖回去。真实的 Mica 观感只能靠手动冒烟。

type ResizeHandler = (event: { payload: { width: number; height: number } }) => void
type FocusHandler = (event: { payload: boolean }) => void

const hoisted = vi.hoisted(() => ({
  resizeHandlers: [] as ResizeHandler[],
  focusHandlers: [] as FocusHandler[],
  isFocusedQueue: [] as Array<Promise<boolean>>,
  applyMaterial: vi.fn(async (): Promise<'acrylic' | 'mica' | ''> => 'acrylic'),
}))

vi.mock('./platform', () => ({ isMac: false, isWindows: true, usesNativeTitlebar: false }))
vi.mock('./utils', () => ({ isTauriRuntime: () => true }))
vi.mock('../api/tauri', () => ({
  api: {
    chatReportNotificationView: vi.fn(async () => {}),
    chatWindowApplyMaterial: () => hoisted.applyMaterial(),
    chatWindowSetOpaque: vi.fn(),
    chatTrafficLightCenterY: vi.fn(),
  },
}))
vi.mock('@tauri-apps/api/window', () => ({
  Effect: { Menu: 'menu' },
  EffectState: { FollowsWindowActiveState: 'followsWindowActiveState' },
  getCurrentWindow: () => ({
    isFocused: () => hoisted.isFocusedQueue.shift() ?? Promise.resolve(true),
    innerSize: () => Promise.resolve({ width: 1200, height: 800 }),
    isMaximized: () => Promise.resolve(false),
    setEffects: () => Promise.resolve(),
    clearEffects: () => Promise.resolve(),
    onResized: (cb: ResizeHandler) => {
      hoisted.resizeHandlers.push(cb)
      return Promise.resolve(() => {})
    },
    onFocusChanged: (cb: FocusHandler) => {
      hoisted.focusHandlers.push(cb)
      return Promise.resolve(() => {})
    },
  }),
}))

const { ChatWindowHost } = await import('./ChatWindowHost')
const { resetChatWindowMaterialCache } = await import('./chatWindowEffects')

/** 假计时器下没有宏任务可等，靠多轮微任务把 IPC promise 链推到底。 */
async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve()
  })
}

const SIDEBAR = { mode: 'acrylic' as const, opacity: 60, blur: 18, showBackground: true }

function renderHost() {
  const { container } = render(
    <ChatWindowHost sidebar={SIDEBAR}>
      <div>chat</div>
    </ChatWindowHost>,
  )
  return container.querySelector('.chat-window-host') as HTMLElement
}

const isTranslucent = (host: HTMLElement) => host.classList.contains('chat-window-host--transparent-shell')

beforeEach(() => {
  vi.useFakeTimers()
  hoisted.resizeHandlers.length = 0
  hoisted.focusHandlers.length = 0
  hoisted.isFocusedQueue = []
  hoisted.applyMaterial.mockClear()
  hoisted.applyMaterial.mockResolvedValue('acrylic')
  resetChatWindowMaterialCache()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('ChatWindowHost 的 Mica 透明外壳', () => {
  it('缩放窗口触发的材质重跑，中途不会撤掉透明外壳', async () => {
    const host = renderHost()
    await flush()
    expect(isTranslucent(host)).toBe(true)

    act(() => {
      hoisted.resizeHandlers.forEach(cb => cb({ payload: { width: 1400, height: 900 } }))
    })
    // 防抖到点、effect 同步重跑的这一帧，正是旧代码闪烁的那一帧。
    act(() => {
      vi.advanceTimersByTime(150)
    })
    expect(isTranslucent(host)).toBe(true)

    await flush()
    expect(isTranslucent(host)).toBe(true)
  })

  it('监听器已报 focused=true 后，补读回来的过期 false 不会盖回去', async () => {
    let resolveGapRead: (focused: boolean) => void = () => {}
    hoisted.isFocusedQueue = [
      Promise.resolve(false),
      new Promise<boolean>(resolve => { resolveGapRead = resolve }),
    ]

    const host = renderHost()
    await flush()
    expect(isTranslucent(host)).toBe(false)

    act(() => {
      hoisted.focusHandlers.forEach(cb => cb({ payload: true }))
    })
    await flush()
    expect(isTranslucent(host)).toBe(true)

    resolveGapRead(false)
    await flush()
    expect(isTranslucent(host)).toBe(true)
  })

  // Acrylic 失焦后仍由 DWM 保持背后的实时模糊，所以侧栏的半透明与 blur 必须留着；
  // 只有 Mica（失活退回实色）才需要让外壳恢复不透明。
  it('失焦后 Acrylic 仍保留透明外壳，Mica 才撤掉', async () => {
    const acrylicHost = renderHost()
    await flush()
    expect(isTranslucent(acrylicHost)).toBe(true)

    act(() => {
      hoisted.focusHandlers.forEach(cb => cb({ payload: false }))
    })
    await flush()
    expect(isTranslucent(acrylicHost)).toBe(true)

    hoisted.applyMaterial.mockResolvedValue('mica')
    resetChatWindowMaterialCache()
    const micaHost = renderHost()
    await flush()
    expect(isTranslucent(micaHost)).toBe(true)

    act(() => {
      hoisted.focusHandlers.forEach(cb => cb({ payload: false }))
    })
    await flush()
    expect(isTranslucent(micaHost)).toBe(false)
  })

  // 纯 CSS 透明模式不该去申请系统材质：材质在 Linux 不存在，Windows 上也只会盖成 Mica 的实色回退。
  it('blur 模式不申请原生材质，但外壳仍是透明的', async () => {
    const { container } = render(
      <ChatWindowHost sidebar={{ mode: 'blur', opacity: 60, blur: 18, showBackground: true }}>
        <div>chat</div>
      </ChatWindowHost>,
    )
    await flush()
    const host = container.querySelector('.chat-window-host') as HTMLElement
    expect(hoisted.applyMaterial).not.toHaveBeenCalled()
    expect(host.classList.contains('chat-window-host--sb-blur')).toBe(true)
    expect(isTranslucent(host)).toBe(true)
  })

  it('把用户背景铺在最底层，并让外壳走透明 scrim', () => {
    const { container } = render(
      <ChatWindowHost
        sidebar={SIDEBAR}
        background={{ image: 'data:image/jpeg;base64,abc', opacity: 40, blur: 12, surfaceOpacity: 82 }}
      >
        <div>chat</div>
      </ChatWindowHost>,
    )
    const host = container.querySelector('.chat-window-host') as HTMLElement
    expect(host.classList.contains('chat-window-host--transparent-shell')).toBe(true)
    // 背景图要铺满整窗：主区/输入区靠这个 class 改成半透明底色（CSS 见 chat-01-main.css）
    expect(host.classList.contains('chat-window-host--custom-bg')).toBe(true)
    const layer = container.querySelector('.chat-window-background') as HTMLElement
    expect(layer).toBeTruthy()
    expect(layer.style.backgroundImage).toContain('data:image/jpeg;base64,abc')
    expect(layer.style.opacity).toBe('0.4')
    expect(layer.style.filter).toBe('blur(12px)')
  })
})
