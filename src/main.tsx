import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App.tsx'
import './styles/app.css'
import './browserDefaults'
import { isTauriRuntime } from './api/tauri'
import { startBackendSettingsSync } from './api/settingsCache'
import {
  getCurrentWindowRole,
  isLightweightWindowRole,
  isRemoteWebDocument,
  needsDesktopEnvironmentRuntime,
} from './utils/windowRole'

const activeTeardowns = new Set<() => void>()
if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    for (const stop of [...activeTeardowns]) stop()
    activeTeardowns.clear()
  })
}

function trackTeardown(stop: () => void): () => void {
  let disposed = false
  const wrapped = () => {
    if (disposed) return
    disposed = true
    activeTeardowns.delete(wrapped)
    stop()
  }
  activeTeardowns.add(wrapped)
  return wrapped
}

async function isLocalHostVersionError(error: unknown): Promise<boolean> {
  if (!(error instanceof Error)) return false
  try {
    const { LocalHostVersionError } = await import('./api/environmentContracts')
    return error instanceof LocalHostVersionError
  } catch {
    return false
  }
}

export async function bootMainApp(options?: { loadModelDatabase?: boolean }): Promise<() => void> {
  let disposed = false
  let stopBackendSettingsSync: (() => void) | undefined
  let stopModelDatabaseSync: (() => void) | undefined

  const teardown = trackTeardown(() => {
    disposed = true
    const stopModels = stopModelDatabaseSync
    stopModelDatabaseSync = undefined
    stopModels?.()
    const stopSettings = stopBackendSettingsSync
    stopBackendSettingsSync = undefined
    stopSettings?.()
  })

  const backendSettingsSync = startBackendSettingsSync().then(
    (stop) => {
      if (disposed) {
        stop()
        return
      }
      stopBackendSettingsSync = stop
    },
    (error) => {
      console.error('[settingsCache] could not subscribe to backend updates', error)
    },
  )

  const shouldLoadModelDatabase =
    options?.loadModelDatabase ?? !isLightweightWindowRole(getCurrentWindowRole())
  if (shouldLoadModelDatabase) {
    try {
      const { startModelDatabaseSync } = await import('./data/modelDatabaseSync')
      if (disposed) {
        await backendSettingsSync
        return teardown
      }
      const stop = await startModelDatabaseSync()
      if (disposed) {
        stop()
      } else {
        stopModelDatabaseSync = stop
      }
    } catch (error) {
      teardown()
      await backendSettingsSync
      throw error
    }
  }

  await backendSettingsSync
  return teardown
}

const bootRemoteWebApp = () => bootMainApp({ loadModelDatabase: true })

const root = typeof document !== 'undefined' ? document.getElementById('root') : null
if (root) {
  const app = <React.StrictMode><App /></React.StrictMode>
  const mountApp = () => ReactDOM.createRoot(root).render(app)

  if (isRemoteWebDocument()) {
    void import('./RemoteWebGate')
      .then(({ RemoteWebGate }) => {
        ReactDOM.createRoot(root).render(
          <RemoteWebGate onAuthenticated={bootRemoteWebApp}>{app}</RemoteWebGate>,
        )
      })
      .catch((error) => {
        console.error('[startup] could not load remote web gate', error)
        root.textContent = '远程连接界面加载失败，请刷新重试。 / Failed to load Remote Web gate. Refresh to retry.'
      })
  } else if (isTauriRuntime()) {
    const role = getCurrentWindowRole()
    let stopDesktopRuntime: (() => void) | undefined
    const startDesktop = async () => {
      if (!needsDesktopEnvironmentRuntime(role)) return
      const {
        getSharedEnvironmentRegistry,
        installDesktopMultiEnvironmentBridge,
        installEnvironmentNavigation,
      } = await import('./environment-runtime/public/index')
      const registry = getSharedEnvironmentRegistry()
      // Resolve the local identity before starting environment-owned reads.
      await registry.start()
      const stopNavigation = installEnvironmentNavigation(registry)
      const stopMultiEnv = installDesktopMultiEnvironmentBridge(registry)
      stopDesktopRuntime = trackTeardown(() => {
        stopMultiEnv()
        stopNavigation()
      })
    }
    void startDesktop()
      .then(() => bootMainApp({ loadModelDatabase: !isLightweightWindowRole(role) }))
      .then(() => { mountApp() })
      .catch(async (error) => {
        stopDesktopRuntime?.()
        console.error('[startup] could not load local data', error)
        // Do not silently show bundled metadata while the backend uses a newer catalog.
        root.textContent = await isLocalHostVersionError(error)
          ? (error as Error).message
          : '本地数据加载失败，请重新打开窗口。 / Local data failed to load. Reopen this window.'
      })
  } else {
    const role = getCurrentWindowRole()
    if (isLightweightWindowRole(role)) {
      mountApp()
    } else {
      // 浏览器预览没有后端目录，挂载前加载打包内的那份；加载失败也照常挂载（模型信息显示为未知）。
      void import('./data/bundledModelDatabase')
        .then((module) => module.loadBundledModelDatabase())
        .catch((error) => console.error('[startup] could not load bundled model database', error))
        .then(mountApp)
    }
  }
}
