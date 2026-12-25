/**
 * 全局快捷键默认值 — 与 `crates/kivio-host-core/src/settings.rs` 的 default_*_hotkey 保持一致。
 * 「恢复默认」与后端冷启动默认共用此表，改一处需同步另一处。
 * 默认仅绑定 Kivio 主窗口开关热键；屏幕辅助工具（翻译 / 截图标注 / Lens）默认留空，按需配置。
 */
export const DEFAULT_HOTKEYS = {
  hotkey: '',
  chatHotkey: 'CommandOrControl+Shift+K',
  closeChatHotkey: 'CommandOrControl+Shift+W',
  screenshotHotkey: '',
  screenshotTextHotkey: '',
  screenshotReplaceHotkey: '',
  screenshotAnnotateHotkey: '',
  lensHotkey: '',
} as const
