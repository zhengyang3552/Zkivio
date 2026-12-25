import * as dialog from '@tauri-apps/plugin-dialog'
import { canUseHostDialogs } from './environmentIpc'
import { environmentView } from './environmentView'

// A path chosen on the desktop is meaningful only on that host. Remote Web
// uses its own dialog adapter. Discard a late selection after a device switch.
export const open: typeof dialog.open = async options => {
  if (!canUseHostDialogs()) return null
  const view = environmentView()
  const result = await dialog.open(options)
  return view === environmentView() ? result : null
}

export const save: typeof dialog.save = async options => {
  if (!canUseHostDialogs()) return null
  const view = environmentView()
  const result = await dialog.save(options)
  return view === environmentView() ? result : null
}

export const confirm: typeof dialog.confirm = async (...args) => {
  if (!canUseHostDialogs()) return false
  const view = environmentView()
  return await dialog.confirm(...args) && view === environmentView()
}
