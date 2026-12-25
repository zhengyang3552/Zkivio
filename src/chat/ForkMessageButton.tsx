import { useContext, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { GitBranch, GitFork } from 'lucide-react'
import { IconButton } from '../components/Button'
import { useT } from '../components/i18n'
import type { ForkConversationOptions } from './api'
import { ForkWorktreeContext, type ForkWorktreeConfig } from './forkWorktreeContext'
import { useCloseAnimation } from './useCloseAnimation'
import { useClampedMenuPosition } from './useClampedMenuPosition'

function ForkOptionsMenu({
  anchor,
  config,
  onSelect,
  onClose: onCloseProp,
}: {
  anchor: { left: number; top: number }
  config: ForkWorktreeConfig
  onSelect: (options: ForkConversationOptions) => void
  onClose: () => void
}) {
  const t = useT()
  const menuRef = useRef<HTMLDivElement>(null)
  const pos = useClampedMenuPosition(menuRef, anchor)
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onCloseProp)
  const close = startClose

  useEffect(() => {
    const onPointerDown = (event: MouseEvent) => {
      if (event.target instanceof Node && menuRef.current?.contains(event.target)) return
      close()
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.stopPropagation()
        close()
      }
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [close])

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      aria-label={t.chatMessageFork}
      className={`kv-menu ${closing ? 'chat-motion-popover-out' : 'chat-motion-popover chat-motion-menu-cascade'} fixed z-[200] w-[256px]`}
      style={{ left: pos.left, top: pos.top }}
      onAnimationEnd={onAnimationEnd}
    >
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item kv-menu-item--stacked"
        onClick={() => {
          close()
          onSelect({ createWorktree: false })
        }}
      >
        <GitFork strokeWidth={1.85} />
        <span className="min-w-0 flex-1 text-left">
          <span className="block text-[12.5px] font-medium leading-4">{t.chatForkHere}</span>
          <span className="mt-0.5 block text-[11px] leading-3.5 text-[var(--text-muted)]">
            {t.chatForkHereDesc}
          </span>
        </span>
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item kv-menu-item--stacked"
        onClick={() => {
          close()
          onSelect({ createWorktree: true, worktreeRepository: config.repository })
        }}
      >
        <GitBranch strokeWidth={1.85} />
        <span className="min-w-0 flex-1 text-left">
          <span className="block text-[12.5px] font-medium leading-4">{t.chatForkNewWorktree}</span>
          <span className="mt-0.5 block text-[11px] leading-3.5 text-[var(--text-muted)]">
            {t.chatForkNewWorktreeDesc}
          </span>
        </span>
      </button>
      {config.dirty && (
        <p className="mt-1 border-t border-[var(--theme-surface-border)] px-2 pb-0.5 pt-1.5 text-[11px] leading-4 text-[var(--text-muted)]">
          {t.chatForkDirtyWorktreeHint}
        </p>
      )}
    </div>,
    document.body,
  )
}

export function ForkMessageButton({
  onFork,
  disabled,
}: {
  onFork?: (options?: ForkConversationOptions) => void
  disabled?: boolean
}) {
  const t = useT()
  const worktreeConfig = useContext(ForkWorktreeContext)
  const [anchor, setAnchor] = useState<{ left: number; top: number } | null>(null)
  const isDisabled = disabled || !onFork
  const hasMenu = Boolean(worktreeConfig) && !isDisabled

  return (
    <>
      <IconButton
        size="xs"
        disabled={isDisabled}
        aria-haspopup={hasMenu ? 'menu' : undefined}
        aria-expanded={hasMenu ? Boolean(anchor) : undefined}
        onClick={(event) => {
          if (!onFork) return
          if (!worktreeConfig) {
            onFork()
            return
          }
          if (anchor) {
            setAnchor(null)
            return
          }
          const rect = event.currentTarget.getBoundingClientRect()
          setAnchor({ left: rect.left, top: rect.bottom + 4 })
        }}
        label={t.chatMessageFork}
        title={t.chatMessageForkHint}
      >
        <GitBranch size={13} strokeWidth={2} />
      </IconButton>
      {anchor && worktreeConfig && onFork && (
        <ForkOptionsMenu
          anchor={anchor}
          config={worktreeConfig}
          onSelect={(options) => onFork(options)}
          onClose={() => setAnchor(null)}
        />
      )}
    </>
  )
}
