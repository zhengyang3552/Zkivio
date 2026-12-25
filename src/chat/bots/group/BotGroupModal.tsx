import { useEffect, useMemo, useRef, useState } from 'react'
import { Check, Search, Trash2, Users, X } from 'lucide-react'
import { api } from '../../../api/tauri'
import type {
  BotGroupReplyMode,
  BotGroupRoom,
  BotSummary,
} from '../../../api/botContracts'
import { Button, IconButton } from '../../../components/Button'
import { notifyError } from '../../../components/appNoticeStore'
import type { Lang } from '../../../components/i18n'
import { Select } from '../../../settings/public/controls'
import { BotAvatar } from '../BotAvatar'
import {
  botErrorMessage,
  confirmAndDeleteBotGroup,
  refreshBotsSnapshot,
  resolveBotInkColor,
  useBotsSnapshot,
} from '../botsStore'
import { BotGroupAvatar } from './BotGroupAvatar'
import { suggestGroupName } from './groupMentions'
import './botGroupRoom.css'

const MIN_GROUP_MEMBERS = 2
const MAX_GROUP_MEMBERS = 12

function encodeReplyModeValue(mode: BotGroupReplyMode): string {
  if (mode.kind === 'all') return 'all'
  if (mode.kind === 'mentions') return 'mentions'
  return `bot:${mode.botId}`
}

function decodeReplyModeValue(value: string, pickedIds: readonly string[]): BotGroupReplyMode {
  if (value === 'all') return { kind: 'all' }
  if (value === 'mentions') return { kind: 'mentions' }
  if (value.startsWith('bot:')) {
    const botId = value.slice(4)
    if (pickedIds.includes(botId)) return { kind: 'bot', botId }
  }
  return { kind: 'all' }
}

export function BotGroupModal({
  open,
  room = null,
  lang = 'zh',
  onClose,
  onSaved,
  onDeleted,
}: {
  open: boolean
  room?: BotGroupRoom | null
  lang?: Lang
  onClose: () => void
  onSaved: (room: BotGroupRoom, isNew: boolean) => void
  onDeleted?: (groupId: string) => void
}) {
  const zh = lang === 'zh'
  const isEdit = Boolean(room)
  const dialogRef = useRef<HTMLDialogElement>(null)
  const nameInputRef = useRef<HTMLInputElement>(null)
  const { bots } = useBotsSnapshot()

  const [name, setName] = useState('')
  const [nameEdited, setNameEdited] = useState(false)
  const [pickedIds, setPickedIds] = useState<string[]>([])
  const [replyModeVal, setReplyModeVal] = useState<string>('all')
  const [search, setSearch] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const initializedKeyRef = useRef<string | null>(null)

  useEffect(() => {
    if (!open) {
      initializedKeyRef.current = null
      return
    }
    const sessionKey = room ? `edit:${room.id}` : 'create'
    if (initializedKeyRef.current === sessionKey) return
    initializedKeyRef.current = sessionKey

    if (room) {
      setName(room.name)
      setNameEdited(true)
      const existingIds = room.members.map((m) => m.botId)
      setPickedIds(existingIds)
      setReplyModeVal(encodeReplyModeValue(room.replyMode))
    } else {
      const initialIds = bots.slice(0, 2).map((b) => b.id)
      const distinctInitial: string[] = []
      const seenNames = new Set<string>()
      for (const b of bots) {
        const key = b.name.trim().toLowerCase()
        if (key && !seenNames.has(key)) {
          seenNames.add(key)
          distinctInitial.push(b.id)
          if (distinctInitial.length === 2) break
        }
      }
      const chosen = distinctInitial.length >= 2 ? distinctInitial : initialIds
      setPickedIds(chosen)
      setName('')
      setNameEdited(false)
      setReplyModeVal('all')
    }
    setSearch('')
    setSubmitting(false)
  }, [bots, open, room])

  useEffect(() => {
    const node = dialogRef.current
    if (!node) return
    if (open) {
      if (!node.open) node.showModal()
      window.setTimeout(() => nameInputRef.current?.focus(), 20)
    } else if (node.open) {
      node.close()
    }
  }, [open])

  const botById = useMemo(() => new Map(bots.map((b) => [b.id, b])), [bots])
  const pickedBots = useMemo(
    () => pickedIds.map((id) => botById.get(id)).filter((b): b is BotSummary => Boolean(b)),
    [botById, pickedIds],
  )

  const leadBot = pickedBots[0]
  const bandColor = leadBot
    ? resolveBotInkColor(
        leadBot.color,
        leadBot.avatar.kind === 'mascot' ? leadBot.avatar.id : null,
      )
    : '#1d6bf0'

  const suggestedName = useMemo(() => suggestGroupName(pickedBots, zh), [pickedBots, zh])
  const effectiveName = nameEdited ? name : (name || suggestedName)

  useEffect(() => {
    if (replyModeVal.startsWith('bot:')) {
      const botId = replyModeVal.slice(4)
      if (!pickedIds.includes(botId)) {
        setReplyModeVal('all')
      }
    }
  }, [pickedIds, replyModeVal])

  const pickedLowerNames = useMemo(() => {
    const map = new Map<string, string>()
    for (const bot of pickedBots) {
      map.set(bot.name.trim().toLowerCase(), bot.id)
    }
    return map
  }, [pickedBots])

  const filteredBots = useMemo(() => {
    const q = search.trim().toLowerCase()
    if (!q) return bots
    return bots.filter(
      (b) =>
        b.name.toLowerCase().includes(q)
        || b.slug.toLowerCase().includes(q)
        || (b.soulSummary ?? '').toLowerCase().includes(q),
    )
  }, [bots, search])

  const replyModeOptions = useMemo(() => {
    const base = [
      {
        value: 'all',
        label: zh ? '全部成员并行回复（未 @ 点名时）' : 'All members reply (when no @mention)',
      },
      {
        value: 'mentions',
        label: zh ? '仅被 @ 点名的成员回复' : 'Only @mentioned members reply',
      },
    ]
    const perBot = pickedBots.map((b) => ({
      value: `bot:${b.id}`,
      label: zh ? `默认由 @${b.name} 主导回复` : `Default to @${b.name}`,
    }))
    return [...base, ...perBot]
  }, [pickedBots, zh])

  const togglePick = (bot: BotSummary) => {
    if (submitting) return
    setPickedIds((prev) => {
      if (prev.includes(bot.id)) {
        return prev.filter((id) => id !== bot.id)
      }
      if (prev.length >= MAX_GROUP_MEMBERS) {
        notifyError(
          zh
            ? `单个群聊最多支持 ${MAX_GROUP_MEMBERS} 位数字员工。`
            : `A group room supports up to ${MAX_GROUP_MEMBERS} bots.`,
        )
        return prev
      }
      const lower = bot.name.trim().toLowerCase()
      const conflictId = pickedLowerNames.get(lower)
      if (conflictId && conflictId !== bot.id) {
        notifyError(
          zh
            ? `群内已存在同名成员「${bot.name}」，请先重命名其中一位以保证 @点名 唯一。`
            : `A member named "${bot.name}" is already selected. Rename one first so @mentions stay unambiguous.`,
        )
        return prev
      }
      return [...prev, bot.id]
    })
  }

  const handleClose = () => {
    if (submitting) return
    onClose()
  }

  const handleSubmit = async () => {
    if (submitting) return
    if (pickedIds.length < MIN_GROUP_MEMBERS) {
      notifyError(
        zh
          ? `请至少选择 ${MIN_GROUP_MEMBERS} 位数字员工组成群聊。`
          : `Select at least ${MIN_GROUP_MEMBERS} bots for a group chat.`,
      )
      return
    }
    const finalName = effectiveName.trim() || suggestedName || (zh ? '数字员工群聊' : 'Bot Group')
    const replyMode = decodeReplyModeValue(replyModeVal, pickedIds)
    setSubmitting(true)
    try {
      const saved = room
        ? await api.botGroupRoomUpdate({
            groupId: room.id,
            revision: room.revision,
            name: finalName,
            botIds: pickedIds,
            replyMode,
          })
        : await api.botGroupRoomCreate({
            name: finalName,
            botIds: pickedIds,
            replyMode,
          })
      await refreshBotsSnapshot()
      onSaved(saved, !room)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSubmitting(false)
    }
  }

  const handleDelete = async () => {
    if (!room || submitting) return
    setSubmitting(true)
    try {
      const deleted = await confirmAndDeleteBotGroup(room, zh)
      if (!deleted) return
      await refreshBotsSnapshot()
      onDeleted?.(room.id)
      onClose()
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="kv-modal kv-bot-group-modal"
      style={{ ['--group-band' as string]: bandColor }}
      onCancel={(e) => {
        e.preventDefault()
        handleClose()
      }}
      onClick={(e) => {
        if (e.target === dialogRef.current) handleClose()
      }}
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
          e.preventDefault()
          void handleSubmit()
        }
      }}
    >
      <div className="kv-bot-group-modal-band" aria-hidden="true" />

      {/* Minimal Top Bar */}
      <div className="relative z-10 flex shrink-0 items-center justify-between">
        <h2 className="text-[14px] font-semibold text-[var(--text)]">
          {isEdit
            ? (zh ? '管理群聊与成员' : 'Manage Group')
            : (zh ? '新建数字员工群聊' : 'New Bot Group')}
        </h2>
        <IconButton
          size="sm"
          variant="ghost"
          label={zh ? '关闭' : 'Close'}
          disabled={submitting}
          onClick={handleClose}
        >
          <X size={15} />
        </IconButton>
      </div>

      <div className="relative z-10 flex min-h-0 flex-1 flex-col gap-4 overflow-hidden">
        {/* Hero Cluster Avatar + Bare Large Title Input (matching NewBotModal) */}
        <div className="flex items-center gap-3.5 pt-0.5">
          <BotGroupAvatar members={pickedBots} size={54} />
          <div className="min-w-0 flex-1">
            <input
              ref={nameInputRef}
              type="text"
              maxLength={80}
              value={nameEdited ? name : ''}
              placeholder={suggestedName || (zh ? '给群聊起个名字…' : 'Name this group…')}
              aria-label={zh ? '群聊名称' : 'Group name'}
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => {
                setNameEdited(true)
                setName(e.target.value)
              }}
              onKeyDown={(e) => {
                if (e.key === 'Tab' && !nameEdited && suggestedName) {
                  setNameEdited(true)
                  setName(suggestedName)
                }
              }}
              className="kv-bot-name-bare-input"
            />
            <p className="mt-1 truncate text-[12px] text-[var(--text-muted)]">
              {zh
                ? `已选 ${pickedIds.length} 位成员 · 独立记忆与群席位上下文`
                : `${pickedIds.length} selected · Independent memory & seat contexts`}
            </p>
          </div>
        </div>

        {/* Member Roster Section */}
        <div className="flex min-h-0 flex-1 flex-col gap-2 overflow-hidden">
          <div className="flex items-center justify-between gap-2">
            <span className="text-[12px] font-medium text-[var(--text-muted)]">
              {zh ? '群成员' : 'Members'}
            </span>
            {bots.length > 5 && (
              <div className="relative w-44">
                <Search
                  size={12.5}
                  className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]"
                />
                <input
                  type="text"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  placeholder={zh ? '搜索…' : 'Filter…'}
                  className="kv-input h-7 w-full pl-7 text-[12px]"
                />
              </div>
            )}
          </div>

          {bots.length < MIN_GROUP_MEMBERS ? (
            <div className="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-[var(--divider)] px-4 py-8 text-center">
              <Users size={22} className="text-[var(--text-muted)]" />
              <p className="text-[13px] font-medium text-[var(--text)]">
                {zh ? '至少需要 2 位数字员工才能组建群聊' : 'At least 2 Bots are needed for a group'}
              </p>
              <p className="text-[12px] text-[var(--text-muted)]">
                {zh ? '请先在侧栏 Bots 旁点击「+」创建更多数字员工。' : 'Create another Bot from the sidebar "+" button first.'}
              </p>
            </div>
          ) : (
            <div className="kv-bot-group-roster-shell custom-scrollbar min-h-0 flex-1 overflow-y-auto">
              {filteredBots.map((bot) => {
                const picked = pickedIds.includes(bot.id)
                const lower = bot.name.trim().toLowerCase()
                const collidingId = pickedLowerNames.get(lower)
                const nameConflict = Boolean(!picked && collidingId && collidingId !== bot.id)
                const runtimeBadge =
                  bot.runtime.agentRuntime.kind === 'external'
                    ? (bot.runtime.agentRuntime.externalAgentId ?? 'CLI')
                    : (bot.runtime.model ?? (zh ? '内置' : 'Built-in'))

                return (
                  <button
                    key={bot.id}
                    type="button"
                    disabled={nameConflict}
                    onClick={() => togglePick(bot)}
                    className={`kv-bot-group-member-card ${picked ? 'is-picked' : ''}`}
                  >
                    <BotAvatar
                      avatar={bot.avatar}
                      color={bot.color}
                      size={28}
                      paused={bot.paused}
                      roundedFull
                    />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="truncate text-[13px] font-medium text-[var(--text)]">
                          {bot.name}
                        </span>
                        <span className="max-w-[140px] truncate rounded bg-[color-mix(in_srgb,var(--text)_5.5%,transparent)] px-1.5 py-0.5 text-[10.5px] text-[var(--text-muted)]">
                          {runtimeBadge}
                        </span>
                        {bot.paused && (
                          <span className="shrink-0 rounded bg-warning/15 px-1.5 py-0.5 text-[10.5px] text-warning">
                            {zh ? '已暂停' : 'Paused'}
                          </span>
                        )}
                      </div>
                      <p className="truncate text-[11.5px] text-[var(--text-muted)]">
                        {nameConflict
                          ? (zh ? '与已选成员同名，不可同时入群' : 'Same name as a selected member')
                          : (bot.soulSummary || `@${bot.slug}`)}
                      </p>
                    </div>
                    <span
                      className={`flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full border transition-colors ${
                        picked
                          ? 'border-[var(--accent)] bg-[var(--accent)] text-white'
                          : 'border-[var(--divider)] bg-transparent text-transparent'
                      }`}
                    >
                      <Check size={11.5} strokeWidth={2.8} />
                    </span>
                  </button>
                )
              })}
            </div>
          )}
        </div>

        {/* Default Reply Mode */}
        <div className="flex items-center justify-between gap-3">
          <span className="shrink-0 text-[12px] font-medium text-[var(--text-muted)]">
            {zh ? '默认谁来回复' : 'Default replies'}
          </span>
          <div className="min-w-0 flex-1 max-w-[290px]">
            <Select
              size="sm"
              value={replyModeVal}
              onChange={setReplyModeVal}
              options={replyModeOptions}
              ariaLabel={zh ? '默认回复规则' : 'Default reply rule'}
            />
          </div>
        </div>
      </div>

      <div className="relative z-10 flex items-center justify-between gap-2 border-t border-[var(--divider)] pt-3">
        <div>
          {isEdit && room && (
            <Button
              variant="danger"
              size="sm"
              disabled={submitting}
              onClick={() => void handleDelete()}
            >
              <Trash2 size={13.5} />
              {zh ? '删除群聊…' : 'Delete…'}
            </Button>
          )}
        </div>
        <div className="flex items-center gap-2">
          <Button
            variant="ghost"
            size="sm"
            disabled={submitting}
            onClick={handleClose}
          >
            {zh ? '取消' : 'Cancel'}
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={submitting || pickedIds.length < MIN_GROUP_MEMBERS}
            onClick={() => void handleSubmit()}
          >
            {submitting
              ? (zh ? '保存中…' : 'Saving…')
              : isEdit
                ? (zh ? '保存修改' : 'Save')
                : (zh ? '创建群聊' : 'Create Group')}
          </Button>
        </div>
      </div>
    </dialog>
  )
}
