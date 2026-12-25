import { useEffect, useId, useRef, useState } from 'react'
import { X } from 'lucide-react'
import { getSettingsCached, updateSettingsCached } from '../api/settingsCache'
import { APPROVAL_POLICY_OPTIONS } from './approvalPolicies'
import { updateProjectApproval } from './projectApproval'
import { isEmbeddedDock } from './dock/useDockCapabilities'
import { environmentView, requireCurrentView } from '../api/environmentView'
import { useLang } from '../components/i18n'
import { Button, IconButton } from '../components/Button'
import { FieldBlock, Input, Select, Toggle } from '../settings/public/controls'
import { ScheduledRuntimeFields } from './scheduledTasks/ScheduledRuntimeFields'
import { actionKinds, emptyProjectDevelopment, projectActionLabels, saveProjectDevelopment, useProjectDevelopment } from './projectDevelopment'
import './scheduledTasks/tasks.css'
import { useCloseAnimation } from './useCloseAnimation'

export function ProjectDevelopmentDialog({ projectId, workdir, canWorktree, onClose }: {
  projectId: string
  workdir: string
  canWorktree: boolean
  onClose: () => void
}) {
  const zh = useLang() === 'zh'
  const [owner] = useState(environmentView)
  const current = useProjectDevelopment(projectId)
  const [prefs, setPrefs] = useState(() => current ?? emptyProjectDevelopment(projectId))
  const [error, setError] = useState('')
  const [existingPolicy, setExistingPolicy] = useState<string>()
  const [policy, setPolicy] = useState<string>()
  const [saving, setSaving] = useState(false)
  const local = isEmbeddedDock()
  const dialog = useRef<HTMLDialogElement>(null)
  const title = useId()
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onClose)
  const labels = projectActionLabels(zh)
  const examples = { setup: 'npm ci', start: 'npm run dev', verify: 'npm test' }
  useEffect(() => {
    const element = dialog.current
    if (!element?.open) element?.showModal?.()
  }, [])
  useEffect(() => {
    let disposed = false
    void getSettingsCached().then(settings => {
      if (!disposed) setExistingPolicy(settings.chatTools?.projectApprovalPolicies?.[projectId] ?? '')
    }).catch(() => {
      if (!disposed) setError(zh ? '无法读取审批设置，其他选项仍可保存。' : 'Could not read permissions. Other preferences can still be saved.')
    })
    return () => { disposed = true }
  }, [projectId, zh])
  const save = async () => {
    if (prefs.previewUrl.trim()) {
      try {
        const url = new URL(prefs.previewUrl)
        if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password
          || !['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname)) throw new Error()
      } catch {
        setError(zh ? '请填写本机开发服务器地址，例如 http://localhost:3000。' : 'Use a local URL such as http://localhost:3000.')
        return
      }
    }
    try {
      setSaving(true)
      requireCurrentView(owner)
      if (local && policy !== undefined && policy !== existingPolicy) {
        await updateSettingsCached(settings => updateProjectApproval(settings, projectId, policy))
      }
      saveProjectDevelopment(owner, prefs)
      startClose()
    } catch (cause) {
      setError(String(cause))
      setSaving(false)
    }
  }
  return <dialog ref={dialog} className={'kv kv-modal overflow-hidden' + (closing ? ' is-closing' : '')}
    style={{ width: 'min(500px, calc(100vw - 32px))', maxWidth: 500, maxHeight: 'calc(100dvh - 48px)', padding: 0 }}
    aria-labelledby={title} onAnimationEnd={onAnimationEnd} onCancel={event => { event.preventDefault(); startClose() }}>
    <div className="flex max-h-[calc(100dvh-48px)] min-h-0 flex-col">
      <header className="flex shrink-0 items-start gap-3 px-5 pb-3 pt-5">
        <div className="min-w-0 flex-1">
          <h2 id={title} className="text-[15px] font-semibold">{zh ? '项目开发设置' : 'Project development'}</h2>
          <p className="truncate text-xs text-[var(--text-muted)]" title={workdir}>{workdir}</p>
        </div>
        <IconButton label={zh ? '关闭' : 'Close'} variant="ghost" onClick={startClose}><X size={16} /></IconButton>
      </header>
      <div className="custom-scrollbar flex min-h-0 flex-col gap-3 overflow-y-auto px-5 pb-4">
        <p className="text-xs text-[var(--text-muted)]">{zh ? '保存在本机，仅用于这台设备上的这个项目。已有对话保留自己的配置。' : 'Saved on this client for this device and project. Existing chats keep their settings.'}</p>
        <ScheduledRuntimeFields target={prefs.target} onChange={target => setPrefs({ ...prefs, target })} />
        <FieldBlock label={zh ? '项目权限 · Kivio Agent' : 'Project permissions · Kivio Agent'}>
          <Select value={policy ?? existingPolicy ?? ''} onChange={setPolicy} disabled={!local || existingPolicy === undefined}
            ariaLabel={zh ? '项目权限' : 'Project permissions'}
            options={[{ value: '', label: zh ? '跟随设备' : 'Device default' },
              ...APPROVAL_POLICY_OPTIONS.map(({ value, label }) => ({
                value, label: zh ? label : value === 'auto' ? 'Full access' : value === 'always_confirm' ? 'Always confirm' : 'Confirm sensitive actions',
              }))]} />
          <p className="text-xs text-[var(--text-muted)]">{local
            ? zh ? '对该项目的内置代理生效，下一轮开始应用。' : 'Applies to built-in agent threads in this project from the next turn.'
            : zh ? '请在项目所在设备修改权限。' : 'Edit permissions on the device hosting this project.'}</p>
        </FieldBlock>
        <div className="flex items-center justify-between gap-3">
          <span className="text-[13px]">{zh ? '首次发送时创建独立工作树' : 'New worktree on first message'}</span>
          <Toggle checked={prefs.worktree} disabled={!canWorktree && !prefs.worktree} ariaLabel={zh ? '独立工作树' : 'New worktree'}
            onChange={worktree => setPrefs({ ...prefs, worktree })} />
        </div>
        {!canWorktree && <p className="text-xs text-[var(--text-muted)]">{zh ? '需要项目根为可写 Git 仓库。' : 'Requires a writable Git repository at the project root.'}</p>}
        <div className="border-t border-[var(--border)] pt-3">
          <h3 className="text-[13px] font-semibold">{zh ? '项目动作' : 'Project actions'}</h3>
          <p className="text-xs text-[var(--text-muted)]">{zh ? '在右栏手动运行，使用所选仓库或工作树。请勿在命令中保存密钥。' : 'Run manually in the selected repository or worktree from the dock. Do not store secrets in commands.'}</p>
        </div>
        {actionKinds.map(kind => <FieldBlock key={kind} label={labels[kind]}>
          <Input aria-label={labels[kind]} value={prefs.actions[kind]} maxLength={2048} placeholder={examples[kind]}
            onChange={command => setPrefs({ ...prefs, actions: { ...prefs.actions, [kind]: command } })} />
        </FieldBlock>)}
        <FieldBlock label={zh ? '开发预览地址' : 'Development preview URL'}>
          <Input aria-label={zh ? '预览地址' : 'Preview URL'} value={prefs.previewUrl} maxLength={1024} placeholder="http://localhost:3000"
            onChange={previewUrl => setPrefs({ ...prefs, previewUrl })} />
        </FieldBlock>
        {error && <p role="alert" className="kv-inline-error">{error}</p>}
      </div>
      <footer className="flex shrink-0 items-center gap-2 border-t border-[var(--border)] bg-[var(--bg-savebar)] px-5 py-3">
        <Button variant="ghost" disabled={saving} onClick={() => {
          setPrefs(emptyProjectDevelopment(projectId))
          if (local && existingPolicy !== undefined) setPolicy('')
        }}>{zh ? '恢复默认' : 'Reset'}</Button>
        <div className="flex-1" />
        <Button onClick={startClose}>{zh ? '取消' : 'Cancel'}</Button>
        <Button variant="primary" disabled={saving} onClick={() => void save()}>{zh ? '保存' : 'Save'}</Button>
      </footer>
    </div>
  </dialog>
}
