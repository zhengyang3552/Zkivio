import { useEffect, useRef, useState, type ReactNode } from 'react'
import { getCurrentWindow, type PhysicalSize } from '@tauri-apps/api/window'
import { api } from '../api/tauri'
import { isMac, isWindows, usesNativeTitlebar } from './platform'
import { isTauriRuntime } from './utils'
import { WindowMaximizedContext } from './windowMaximizedContext'
import { syncChatWindowEffect, type ChatEffectPlatform } from './chatWindowEffects'
import { presetUsesCssTransparency, resolveSidebarPreset, surfaceHostModifiers } from './sidebarAppearance'
import type { SurfacePreset } from '../api/tauri'
import { observeNotificationView } from './notificationView'

export type ChatWindowBackground = {
  /** data URL；空串 = 不启用。 */
  image: string
  /** 0–100 */
  opacity: number
  /** 0–40px */
  blur: number
  /** 背景图之上默认底色的浓度 0–100。 */
  surfaceOpacity: number
}

export type ChatWindowSidebar = {
  /** 侧栏是否跟背景用同一套模板透出；关掉就是实色面板。 */
  transparent: boolean
  /** 与背景共用的效果模板。 */
  preset: SurfacePreset
  /** 自定义模板下侧栏面板的浓度 0–100。 */
  opacity: number
  /** 自定义模板下侧栏面板的半径 0–40px。 */
  blur: number
}

type ChatWindowHostProps = {
  children: ReactNode
  sidebar: ChatWindowSidebar
  background?: ChatWindowBackground
}

const effectPlatform: ChatEffectPlatform = isMac ? 'macos' : isWindows ? 'windows' : 'linux'

/** 材质变体要跟应用主题走（见 chatWindowEffects）。主题由 App.tsx 切 html.dark 类，
 *  没有事件可订阅，只能观察 class。 */
function useDocumentDark(): boolean {
  const [dark, setDark] = useState(() => document.documentElement.classList.contains('dark'))
  useEffect(() => {
    const root = document.documentElement
    const observer = new MutationObserver(() => setDark(root.classList.contains('dark')))
    observer.observe(root, { attributes: true, attributeFilter: ['class'] })
    return () => observer.disconnect()
  }, [])
  return dark
}

/**
 * Chat 专用窗口外壳：Windows 自绘圆角边缘，最大化时收起圆角；
 * macOS 全屏时系统隐藏交通灯，撤掉顶栏为灯预留的左缩进（否则空一大块）；
 * 并驱动系统窗口材质（macOS Menu / Windows DWM 亚克力）的开关。
 */
export function ChatWindowHost({ children, sidebar, background }: ChatWindowHostProps) {
  const backgroundImage = background?.image?.trim() ?? ''
  const hasBackground = backgroundImage.length > 0
  const preset = sidebar.preset
  const sidebarPreset = resolveSidebarPreset({
    transparent: sidebar.transparent,
    preset,
    hasBackground,
    // 只有 Windows / macOS 建窗时开 transparent(true)；Linux 窗口不透明。
    windowTransparent: isMac || isWindows,
  })
  const cssTransparent = presetUsesCssTransparency(preset)
  // 要不要系统材质：
  // - 亚克力模板本来就要；
  // - Windows 上「模糊 / 自定义(带半径)」且**没有背景图**时也要 —— CSS 的 backdrop-filter
  //   只能糊页面内的背景图，糊不了窗口背后的桌面；没图时如果不给 DWM 材质，透出来的就是
  //   一张生桌面（标题照样压在壁纸上）。
  // - 「纯透」不给：那个模板的语义就是直接看桌面。
  const wantsSystemMaterial = preset === 'acrylic'
    || (isWindows && !hasBackground
      && (preset === 'blur' || (preset === 'custom' && (background?.blur ?? 0) > 0)))
  // 亚克力的薄底浓度跟明暗走（跟侧栏同一档），所以要先拿到当前明暗。
  const dark = useDocumentDark()
  const surfaceModifiers = surfaceHostModifiers({
    preset,
    sidebarPreset,
    surfaceOpacity: background?.surfaceOpacity,
    surfaceBlur: background?.blur,
    sidebarOpacity: sidebar.opacity,
    sidebarBlur: sidebar.blur,
    dark,
  })


  const backgroundLayer = hasBackground ? (
    <div
      aria-hidden="true"
      className="chat-window-background"
      style={{
        backgroundImage: `url("${backgroundImage}")`,
        opacity: Math.min(100, Math.max(0, background?.opacity ?? 100)) / 100,
        filter: background?.blur ? `blur(${Math.min(40, Math.max(0, background.blur))}px)` : undefined,
      }}
    />
  ) : null
  useEffect(() => {
    if (!isTauriRuntime()) return
    return observeNotificationView(api.chatReportNotificationView)
  }, [])
  const [maximized, setMaximized] = useState(false)
  const [nativeEffectActive, setNativeEffectActive] = useState(false)

  // 原生材质 / CSS 透明模板 / 背景图共用同一套「透明外壳 + 底色」：只要有一个生效，
  // shell 就让位给后面的材质 / 背景图，并由 --kv-surface-fill 铺那层浓度（没有背景图也照样生效）。
  // acrylic 以材质是否真的上了为准（Mica 失活退回实色，外壳必须跟上）。
  const shellTransparent = nativeEffectActive || cssTransparent || hasBackground

  // 浮层（右键菜单 / 模型选择器 / kv-modal / 提示条）走 createPortal 挂到 body 上，落在宿主子树之外，
  // 拿不到宿主上的 --kv-surface-*。把浓度镜像到 body，浮层才能和内容块用同一个「底色之上抬一档」。
  const surfaceScrim = String(
    (surfaceModifiers.style as Record<string, string | number | undefined>)['--kv-surface-scrim'] ?? '',
  )
  useEffect(() => {
    if (!shellTransparent) return
    const root = document.body
    root.classList.add('chat-root-glass')
    root.style.setProperty('--kv-surface-scrim', surfaceScrim)
    return () => {
      root.classList.remove('chat-root-glass')
      root.style.removeProperty('--kv-surface-scrim')
    }
  }, [shellTransparent, surfaceScrim])
  const [effectInput, setEffectInput] = useState<{
    focused: boolean
    size: PhysicalSize
  } | null>(null)
  // DWM mutations cannot be cancelled once invoke() has crossed the IPC boundary.
  // Serialize them so an older theme/focus request can never land after the latest one.
  const effectSyncQueueRef = useRef<Promise<void>>(Promise.resolve())
  const effectSyncGenerationRef = useRef(0)
  // mac 全屏：以 isFullscreen() 为权威（菜单栏「始终显示」时 innerHeight 到不了 screen.height，
  // 纯几何判定会漏判，顶栏 pl-[92px] 留出空块）。
  //
  // 几何只允许「关」全屏态，绝不单靠贴屏「开」——否则取消最小化 / 窗口动画贴屏的末帧
  // 会误撤缩进，和已显示的交通灯重叠闪一下；随后 IPC 回 false 又恢复，就是用户看到的闪烁。
  // 退出动画中段 isFullscreen 仍可能 true，但尺寸已离开全屏、灯已画回，同样必须立刻恢复缩进。
  // IPC 用 generation 丢弃过期响应，避免先发出的 true 在后发出的 false 之后才回来把状态打脏。
  const [macFullscreen, setMacFullscreen] = useState(false)

  useEffect(() => {
    if (!usesNativeTitlebar) return

    let cancelled = false
    let unlisten: (() => void) | undefined
    let generation = 0

    /** 尺寸已明显不是全屏（含退出动画中段）。用 availHeight：菜单栏常显的稳定全屏仍 ≥ availHeight。 */
    const clearlyNotFullscreen = () =>
      window.innerWidth < window.screen.width - 2 ||
      window.innerHeight < window.screen.availHeight - 2

    const syncIpc = async () => {
      if (!isTauriRuntime()) {
        // 浏览器预览无 IPC：只能用严格贴 screen 的几何。
        const full =
          window.innerWidth >= window.screen.width - 2 &&
          window.innerHeight >= window.screen.height - 2
        if (!cancelled) setMacFullscreen(full)
        return
      }
      const gen = ++generation
      try {
        const fs = await getCurrentWindow().isFullscreen()
        if (cancelled || gen !== generation) return
        // fs 但已离开全屏尺寸 = 退出动画：灯已显，保持缩进。
        setMacFullscreen(fs && !clearlyNotFullscreen())
      } catch {
        if (!cancelled && gen === generation) setMacFullscreen(false)
      }
    }

    const onResize = () => {
      if (clearlyNotFullscreen()) setMacFullscreen(false)
      void syncIpc()
    }

    void syncIpc()
    window.addEventListener('resize', onResize)

    void (async () => {
      if (!isTauriRuntime()) return
      try {
        unlisten = await getCurrentWindow().onResized(() => {
          void syncIpc()
        })
      } catch {
        // ignore
      }
    })()

    return () => {
      cancelled = true
      window.removeEventListener('resize', onResize)
      unlisten?.()
    }
  }, [])

  // 页面布局是基准：只把按钮的中心传给原生窗口，不用交通灯位置改页面。
  useEffect(() => {
    if (!usesNativeTitlebar || !isTauriRuntime()) return
    let cancelled = false
    let generation = 0
    let timer: ReturnType<typeof setTimeout> | undefined
    const stops: (() => void)[] = []
    const measure = async (gen: number, attempt = 0) => {
      const buttons = document.querySelectorAll<HTMLElement>('.chat-titlebar-row button')
      const rect = Array.from(buttons, button => button.getBoundingClientRect())
        .find(rect => rect.width > 0 && rect.height > 0 && rect.right > 0)
      const center = rect ? rect.top + rect.height / 2 : null
      const y = center != null
        ? await api.chatTrafficLightCenterY(center).catch(() => null)
        : null
      if (cancelled || gen !== generation) return
      if ((attempt === 0 || y == null || center == null || Math.abs(y - center) > 0.5) && attempt < 3) {
        timer = setTimeout(() => void measure(gen, attempt + 1), 250)
      }
    }
    const schedule = () => {
      if (cancelled) return
      const gen = ++generation
      clearTimeout(timer)
      timer = setTimeout(() => void measure(gen), 150)
    }
    const observer = new MutationObserver(records => {
      // Lazy routes may mount the titlebar after startup retries end.
      // Ignore unrelated message/stream mutations instead of polling the page.
      if (records.some(record => record.type === 'attributes'
        || [...record.addedNodes, ...record.removedNodes].some(node => node instanceof Element
          && (node.closest('.chat-titlebar-row') || node.querySelector('.chat-titlebar-row'))))) schedule()
    })
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] })
    observer.observe(document.body, { childList: true, subtree: true })
    window.addEventListener('resize', schedule)
    window.addEventListener('focus', schedule)
    window.addEventListener('blur', schedule)
    window.addEventListener('hashchange', schedule)
    const win = getCurrentWindow()
    void win.onResized(schedule).then(stop => cancelled ? stop() : stops.push(stop)).catch(() => {})
    void win.onFocusChanged(schedule).then(stop => cancelled ? stop() : stops.push(stop)).catch(() => {})
    void measure(++generation)
    return () => {
      cancelled = true
      clearTimeout(timer)
      stops.forEach(stop => stop())
      observer.disconnect()
      window.removeEventListener('resize', schedule)
      window.removeEventListener('focus', schedule)
      window.removeEventListener('blur', schedule)
      window.removeEventListener('hashchange', schedule)
    }
  }, [])

  useEffect(() => {
    if (!isTauriRuntime() || usesNativeTitlebar) return

    let cancelled = false
    let unlisten: (() => void) | undefined
    let timer: ReturnType<typeof setTimeout> | undefined

    const syncMaximized = async () => {
      try {
        const next = await getCurrentWindow().isMaximized()
        if (!cancelled) setMaximized(next)
      } catch {
        // ignore
      }
    }

    const setup = async () => {
      await syncMaximized()
      // resize 事件在拖动伸缩时高频触发；isMaximized() 是一次 IPC 往返。只在伸缩停止后查一次，
      // 避免每帧 IPC 洪流拖慢窗口伸缩。最大化/还原是离散动作，延迟 ~150ms 更新圆角无感知。
      const handler = await getCurrentWindow().onResized(() => {
        if (timer !== undefined) clearTimeout(timer)
        timer = setTimeout(() => {
          void syncMaximized()
        }, 150)
      })
      if (cancelled) {
        handler()
      } else {
        unlisten = handler
      }
    }

    void setup()
    return () => {
      cancelled = true
      if (timer !== undefined) clearTimeout(timer)
      unlisten?.()
    }
  }, [])

  // 系统窗口材质的输入采集：物理尺寸 + 焦点。系统材质在失焦时由 DWM 自己换成实色
  // （Win11 所有应用都这样，颜色跟着 DWMWA_USE_IMMERSIVE_DARK_MODE），所以不需要在失焦帧
  // 撤掉透明 CSS 外壳 —— 那会让整个窗口在切换瞬间闪一下不透明。
  useEffect(() => {
    if (!isTauriRuntime() || effectPlatform === 'linux') return

    const win = getCurrentWindow()
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const stops: Array<() => void> = []

    const push = (next: Partial<{ focused: boolean; size: PhysicalSize }>) => {
      if (!cancelled) setEffectInput(previous => previous ? { ...previous, ...next } : previous)
    }

    void (async () => {
      try {
        const [focused, size] = await Promise.all([win.isFocused(), win.innerSize()])
        if (cancelled) return
        setEffectInput({ focused, size })

        const stop = await win.onResized(({ payload }) => {
          if (timer !== undefined) clearTimeout(timer)
          timer = setTimeout(() => {
            push({ size: payload })
          }, 150)
        })
        cancelled ? stop() : stops.push(stop)

        if (effectPlatform === 'windows') {
          // 移动窗口不需要重设 DWM：亚克力是 per-HWND 属性，跨屏由 DWM 自己重绘；
          // 跨屏 DPI 变化会带来 WM_SIZE，走上面的 onResized 就够了。

          let focusEventSeen = false
          const stopFocus = await win.onFocusChanged(({ payload }) => {
            focusEventSeen = true
            push({ focused: payload })
          })
          cancelled ? stopFocus() : stops.push(stopFocus)

          // Close the gap between the first isFocused() snapshot and listener
          // installation. A deactivation in that interval would otherwise leave
          // the transparent class stuck until the next focus transition.
          // 监听器一旦报过值，它就是更新的事实 —— 这次补读只可能是过期快照，丢掉。
          const latestFocused = await win.isFocused()
          if (cancelled || focusEventSeen) return
          if (!latestFocused) push({ focused: false })
          push({ focused: latestFocused })
        }
      } catch {
        if (!cancelled) setNativeEffectActive(false)
      }
    })()

    return () => {
      cancelled = true
      if (timer !== undefined) clearTimeout(timer)
      stops.forEach(stop => stop())
    }
  }, [])

  // 材质应用：调用严格串行，generation 只允许最后一份结果控制透明外壳。
  // React effect 的 cancelled 只能阻止 setState，阻止不了已发出的原生 DWM 调用；若不排队，
  // 旧的 light/focus 请求可能在新的 dark/focus 请求之后才落地，制造偶发混合主题。
  useEffect(() => {
    if (!isTauriRuntime() || effectPlatform === 'linux' || !effectInput) return
    let cancelled = false
    const generation = ++effectSyncGenerationRef.current

    // 这里刻意不预先 setNativeEffectActive(false)：尺寸变化也会重跑本 effect，预清等于
    // 「撤透明外壳 → 等一次 IPC → 再加回来」，拖动/缩放窗口时肉眼一闪。失焦那一帧的
    // fail-closed 由 onFocusChanged 同帧完成，不需要在这里再兜一遍。

    const task = effectSyncQueueRef.current
      .catch(() => {})
      .then(async () => {
        if (cancelled) return
        const active = await syncChatWindowEffect(
          getCurrentWindow(),
          effectPlatform,
          // 只有要材质的模板才申请；其它模式靠 CSS 自己透。
          wantsSystemMaterial,
          effectInput.focused,
          effectInput.size,
          dark,
        )
        if (cancelled || generation !== effectSyncGenerationRef.current) return
        setNativeEffectActive(active)
        // 材质没上、也不靠 CSS 透出背后时，把窗口设回 opaque：内容本来铺满整窗，非 opaque
        // 只是白付合成开销（台前调度缩放整窗时掉帧）。macOS 专属，其他平台后端 no-op。
        if (effectPlatform === 'macos') {
          void api.chatWindowSetOpaque(!(active || cssTransparent || hasBackground))
        }
      })
    effectSyncQueueRef.current = task

    return () => {
      cancelled = true
    }
  }, [wantsSystemMaterial, cssTransparent, hasBackground, effectInput, dark])

  const transparentShellClass = shellTransparent ? ' chat-window-host--transparent-shell' : ''
  // 有背景图时额外标记（仅用于区分「有没有壁纸」；铺底色的规则已经改挂 --transparent-shell，
  // 没有背景图但开着系统材质 / CSS 透明模板时同样生效）。
  const customBackgroundClass = hasBackground ? ' chat-window-host--custom-bg' : ''

  if (usesNativeTitlebar) {
    return (
      <div
        className={`chat-window-host chat-window-host--mac-titlebar h-full w-full${macFullscreen ? ' chat-window-host--mac-fullscreen' : ''}${transparentShellClass}${customBackgroundClass}${surfaceModifiers.className}`}
        style={surfaceModifiers.style}
      >
        {backgroundLayer}
        {children}
      </div>
    )
  }

  const hostClassName = [
    'chat-window-host h-full w-full',
    isWindows ? 'chat-window-host--win' : '',
    maximized ? 'chat-window-host--maximized' : '',
    shellTransparent ? 'chat-window-host--transparent-shell' : '',
    hasBackground ? 'chat-window-host--custom-bg' : '',
    surfaceModifiers.className.trim(),
  ].filter(Boolean).join(' ')

  return (
    <WindowMaximizedContext.Provider value={maximized}>
      <div className={hostClassName} style={surfaceModifiers.style}>
        {backgroundLayer}
        {children}
      </div>
    </WindowMaximizedContext.Provider>
  )
}
