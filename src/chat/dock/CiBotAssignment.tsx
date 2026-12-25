import type { LinkedPullRequest } from '../../api/dockContracts'
import type { I18n } from '../../components/i18n'
import { Select } from '../../settings/public/controls'
import { useBotsSnapshot } from '../bots/botsStore'

export function CiBotAssignment({ ci, watching, t, disabled, assign }: {
  ci: LinkedPullRequest['ci']
  watching: boolean
  t: I18n
  disabled: boolean
  assign: (id: string) => void
}) {
  const { bots } = useBotsSnapshot()
  const selected = ci?.botId ?? ''
  const options = bots.filter(b => !b.paused || b.id === selected).map(b => ({
    value: b.id, label: b.paused ? b.name + ' · ' + t.prCiPaused : b.name,
  }))
  if (!options.length && !ci) return null
  if (ci && !options.some(b => b.value === selected)) options.push({ value: selected, label: t.prCiMissing })
  if (watching) options.unshift({ value: '', label: t.prCiCurrent })
  const phases: Record<string, string> = {
    watching: t.prCiWatching,
    pending: t.prCiPending,
    queued: t.prCiQueued,
    working: t.prCiWorking,
    waiting: t.prCiWaiting,
    needs_input: t.prCiNeedsInput,
    reply_pending: t.prCiReplyPending,
    completed: t.prCiCompleted,
    failed: t.prCiFailed,
    reply_failed: t.prCiReplyFailed,
    paused: t.prCiPaused,
    unavailable: t.prCiMissing,
  }
  const phase = ci && Object.hasOwn(phases, ci.phase) ? phases[ci.phase] : null
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <div className="flex items-center gap-2">
        <span className="shrink-0 text-xs text-muted-foreground">{t.prCiWhen}</span>
        <div className="min-w-0 flex-1">
          <Select size="sm" value={selected} onChange={id => { if (id !== selected) assign(id) }} disabled={disabled}
            ariaLabel={t.prCiWhen} title={t.prCiHint}
            placeholder={t.prCiChoose} options={options} />
        </div>
      </div>
      <div className="text-xs text-muted-foreground" role="status">
        {ci ? <><code title={ci.head}>{ci.head.slice(0, 8)}</code> · {phase ?? t.prWatching}</> : t.prCiHint}
      </div>
    </div>
  )
}
