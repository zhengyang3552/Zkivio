import { useEffect, useRef } from 'react'
import { pushEscapeHandler } from '../components/escapeStack'

/**
 * 弹窗 Esc 关闭（接入全局 LIFO Escape Stack，不抢原生 `<dialog>` 或后打开的下拉列表/菜单）。
 * 配合弹窗容器上的 `data-own-escape`，避免 SettingsShell 捕获阶段直接关掉整个设置页。
 */
export function useModalEscape(onClose: () => void, active = true) {
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose
  useEffect(() => {
    if (!active) return
    return pushEscapeHandler(() => onCloseRef.current(), {
      canHandle: () => !document.querySelector('dialog[open]'),
    })
  }, [active])
}
