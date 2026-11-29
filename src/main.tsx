import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App.tsx'
import './styles/app.css'
import 'streamdown/styles.css'
import './browserDefaults'
import { isTauriRuntime } from './api/tauri'
import { startBackendSettingsSync } from './api/settingsCache'
import { startModelDatabaseSync } from './data/modelDatabaseSync'

if (isTauriRuntime()) {
  const backendSettingsSync = startBackendSettingsSync().catch((error) => {
    console.error('[settingsCache] could not subscribe to backend updates', error)
    return () => {}
  })
  if (import.meta.hot) import.meta.hot.dispose(() => { void backendSettingsSync.then((stop) => stop()) })
}

// React 应用入口文件
// 使用 createRoot 将 App 组件挂载到 DOM 的 #root 元素上
function mountApp() {
  ReactDOM.createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>,
  )
}

if (isTauriRuntime()) {
  // 启动链路里的模型库同步是「有则更好」，失败不该让窗口只剩一行错误：
  //   - 模型库同步：失败就继续用磁盘上已有的目录，不把整个应用卡在启动前。
  // 真正的加载失败由 App 自己的错误界面呈现，这里只记录原因。
  void (async () => {
    let stop: () => void = () => {}
    try {
      stop = await startModelDatabaseSync()
    } catch (error) {
      console.error('[startup] could not sync the model database', error)
    }
    if (import.meta.hot) import.meta.hot.dispose(stop)
    mountApp()
  })()
} else {
  // 浏览器预览没有后端目录，挂载前加载打包内的那份；加载失败也照常挂载（模型信息显示为未知）。
  void import('./data/bundledModelDatabase')
    .then((module) => module.loadBundledModelDatabase())
    .catch((error) => console.error('[startup] could not load bundled model database', error))
    .then(mountApp)
}
