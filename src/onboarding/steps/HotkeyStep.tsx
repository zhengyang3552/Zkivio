import { useEffect, useState, type CSSProperties } from 'react'
import type { Settings } from '../../api/tauri'
import { HotkeyInput } from '../../settings/public/controls'
import type { I18n } from '../../components/i18n'
import { buildHotkey, formatHotkey, getPlatform } from '../../settings/public/hotkeys'
import { OnboardingFormRow } from '../OnboardingFormRow'
import { OnboardingBlock, OnboardingStepFrame } from '../OnboardingStepFrame'

type RecordingTarget = 'chat' | 'closeChat'

type HotkeyStepProps = {
  t: I18n
  settings: Settings
  onChange: (settings: Settings) => void
}

type HotkeyField = {
  id: RecordingTarget
  label: string
  hint: string
  value: string
  placeholder: string
  error?: string
  onClear: () => void
}

/**
 * 「快捷键」插画：把正在关注的那一组快捷键画成实体键帽，依次按下；录到新组合时键帽重新落位。
 * 录制中显示等待按键的空键帽。
 */
function KeycapArt({ t, label, hotkey, recording }: { t: I18n; label: string; hotkey: string; recording: boolean }) {
  const keys = hotkey.trim() ? formatHotkey(hotkey, getPlatform()) : []
  return (
    <div className={`ob-keys${recording ? ' is-recording' : ''}`}>
      <div key={recording ? 'recording' : hotkey} className="ob-keys-row">
        {recording || keys.length === 0 ? (
          <span className="ob-cap ob-cap--ghost">{recording ? t.hotkeyRecordingPlaceholder : t.onboardingDoneNotConfigured}</span>
        ) : keys.map((key, index) => (
          <span key={`${key}-${index}`} className={`ob-cap${key.length > 1 ? ' ob-cap--wide' : ''}`} style={{ '--k': index } as CSSProperties}>
            <span className="ob-cap-face">{key}</span>
          </span>
        ))}
      </div>
      <div className="ob-keys-caption">
        <span className="ob-keys-dot" />
        {label}
      </div>
    </div>
  )
}

export function HotkeyStep({ t, settings, onChange }: HotkeyStepProps) {
  const [recordingTarget, setRecordingTarget] = useState<RecordingTarget | null>(null)
  const [focusTarget, setFocusTarget] = useState<RecordingTarget>('chat')

  useEffect(() => {
    if (!recordingTarget) return
    const handleKeyDown = (event: KeyboardEvent) => {
      event.preventDefault()
      event.stopPropagation()
      if (event.key === 'Escape') {
        setRecordingTarget(null)
        return
      }
      const hotkey = buildHotkey(event)
      if (!hotkey) return

      switch (recordingTarget) {
        case 'chat':
          onChange({ ...settings, chatHotkey: hotkey })
          break
        case 'closeChat':
          onChange({ ...settings, closeChatHotkey: hotkey })
          break
      }
      setRecordingTarget(null)
    }
    window.addEventListener('keydown', handleKeyDown, true)
    return () => window.removeEventListener('keydown', handleKeyDown, true)
  }, [onChange, recordingTarget, settings])

  const chatKey = (settings.chatHotkey || '').trim().toLowerCase()
  const closeChatKey = (settings.closeChatHotkey || '').trim().toLowerCase()
  const duplicateChatHotkeys = Boolean(chatKey && closeChatKey && chatKey === closeChatKey)

  const fields: HotkeyField[] = [
    {
      id: 'chat',
      label: t.chatHotkeyLabel,
      hint: t.onboardingHotkeyChatHint,
      value: settings.chatHotkey || '',
      placeholder: 'CommandOrControl+Shift+K',
      error: duplicateChatHotkeys ? t.hotkeyConflictWith.replace('{partner}', t.hotkeyScopeCloseChat) : undefined,
      onClear: () => onChange({ ...settings, chatHotkey: '' }),
    },
    {
      id: 'closeChat',
      label: t.closeChatHotkeyLabel,
      hint: t.onboardingHotkeyCloseChatHint,
      value: settings.closeChatHotkey || '',
      placeholder: 'CommandOrControl+Shift+W',
      error: duplicateChatHotkeys ? t.hotkeyConflictWith.replace('{partner}', t.hotkeyScopeChat) : undefined,
      onClear: () => onChange({ ...settings, closeChatHotkey: '' }),
    },
  ]

  const focused = fields.find((field) => field.id === (recordingTarget ?? focusTarget)) ?? fields[0]

  return (
    <OnboardingStepFrame
      index={4}
      eyebrow={t.onboardingStepHotkey}
      title={t.onboardingHotkeyTitle}
      subtitle={t.onboardingHotkeyDesc}
      art={<KeycapArt t={t} label={focused.label} hotkey={focused.value} recording={recordingTarget !== null} />}
    >
      <OnboardingBlock order={0} label={t.onboardingHotkeySectionChat}>
        {fields.map((field) => (
          <div
            key={field.id}
            className={`ob-hotkey-row${focused.id === field.id ? ' is-focused' : ''}`}
            onPointerEnter={() => { if (!recordingTarget) setFocusTarget(field.id) }}
            onFocus={() => { if (!recordingTarget) setFocusTarget(field.id) }}
          >
            <OnboardingFormRow label={field.label} hint={field.hint} stack>
              <div className="onboarding-hotkey-control">
                <HotkeyInput
                  value={field.value}
                  placeholder={field.placeholder}
                  recording={recordingTarget === field.id}
                  onToggleRecording={() => {
                    setFocusTarget(field.id)
                    setRecordingTarget((current) => (current === field.id ? null : field.id))
                  }}
                  recordLabel={t.hotkeyRecord}
                  recordingLabel={t.hotkeyRecording}
                  recordingPlaceholder={t.hotkeyRecordingPlaceholder}
                  onClear={field.onClear}
                  clearLabel={t.hotkeyClear}
                  error={field.error}
                />
              </div>
            </OnboardingFormRow>
          </div>
        ))}
      </OnboardingBlock>
    </OnboardingStepFrame>
  )
}
