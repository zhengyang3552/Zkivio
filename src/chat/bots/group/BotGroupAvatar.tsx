import type { CSSProperties } from 'react'
import { Users } from 'lucide-react'
import type { BotSummary } from '../../../api/botContracts'
import { BotAvatar } from '../BotAvatar'

export interface BotGroupAvatarMember {
  id: string
  name?: string
  avatar: BotSummary['avatar']
  color?: string | null
  paused?: boolean
}

/**
 * Overlapping organic face cluster (no boxy outer border), used in Sidebar rows,
 * Group Modal hero, and compact badges.
 * - For mascots: uses silhouette-following SVG halo on large surfaces (`size > 26`)
 *   and crisp subtle drop-shadow at compact sidebar sizes (`size <= 26`) so no white
 *   halo clashes against gray/tinted sidebar active rows.
 * - For circular emoji/image tiles: uses a subtle surface ring cutout.
 */
export function BotGroupAvatar({
  members,
  size = 24,
  className = '',
}: {
  members: readonly BotGroupAvatarMember[]
  size?: number
  className?: string
}) {
  const visible = members.slice(0, 4)
  const extraCount = Math.max(0, members.length - 3)
  const useSvgHalo = size > 26

  const itemStyle = (m: BotGroupAvatarMember, idx: number, pos?: CSSProperties): CSSProperties => {
    const isMascot = m.avatar.kind === 'mascot'
    return {
      ...pos,
      ...(idx > 0 && !isMascot
        ? { boxShadow: '0 0 0 1.25px var(--theme-surface)' }
        : idx > 0 && !useSvgHalo
          ? { filter: 'drop-shadow(0 0.5px 1px rgb(15 23 42 / 24%))' }
          : undefined),
    }
  }

  if (visible.length === 0) {
    return (
      <span
        className={`inline-flex shrink-0 select-none items-center justify-center rounded-full border border-dashed border-[var(--divider)] text-[var(--text-muted)] ${className}`}
        style={{ width: `${size}px`, height: `${size}px` }}
      >
        <Users size={Math.max(11, Math.round(size * 0.52))} strokeWidth={1.75} />
      </span>
    )
  }

  if (visible.length === 1) {
    return (
      <BotAvatar
        avatar={visible[0].avatar}
        color={visible[0].color ?? undefined}
        paused={visible[0].paused}
        size={size}
        roundedFull
        className={className}
      />
    )
  }

  if (visible.length === 2) {
    const face = Math.max(13, Math.round(size * 0.66))
    return (
      <span
        className={`relative inline-block shrink-0 select-none ${className}`}
        style={{ width: `${size}px`, height: `${size}px` }}
      >
        <span className="absolute left-0 top-0" style={itemStyle(visible[0], 0)}>
          <BotAvatar
            avatar={visible[0].avatar}
            color={visible[0].color ?? undefined}
            paused={visible[0].paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
        <span
          className={`absolute bottom-0 right-0 z-10 ${visible[1].avatar.kind === 'mascot' ? '' : 'rounded-full'}`}
          style={itemStyle(visible[1], 1)}
        >
          <BotAvatar
            avatar={visible[1].avatar}
            color={visible[1].color ?? undefined}
            paused={visible[1].paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
      </span>
    )
  }

  if (visible.length === 3) {
    const face = Math.max(12, Math.round(size * 0.58))
    const topLeft = Math.round((size - face) / 2)
    return (
      <span
        className={`relative inline-block shrink-0 select-none ${className}`}
        style={{ width: `${size}px`, height: `${size}px` }}
      >
        <span
          className="absolute top-0 z-[1]"
          style={itemStyle(visible[0], 0, { left: `${topLeft}px` })}
        >
          <BotAvatar
            avatar={visible[0].avatar}
            color={visible[0].color ?? undefined}
            paused={visible[0].paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
        <span
          className={`absolute bottom-0 left-0 z-[2] ${visible[1].avatar.kind === 'mascot' ? '' : 'rounded-full'}`}
          style={itemStyle(visible[1], 1)}
        >
          <BotAvatar
            avatar={visible[1].avatar}
            color={visible[1].color ?? undefined}
            paused={visible[1].paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
        <span
          className={`absolute bottom-0 right-0 z-[3] ${visible[2].avatar.kind === 'mascot' ? '' : 'rounded-full'}`}
          style={itemStyle(visible[2], 2)}
        >
          <BotAvatar
            avatar={visible[2].avatar}
            color={visible[2].color ?? undefined}
            paused={visible[2].paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
      </span>
    )
  }

  // 4+ members: 2x2 organic cluster without any outer box; 4th slot shows +N when >4 & large enough
  const face = Math.max(11, Math.round(size * 0.54))
  const showOverflowNumber = members.length > 4 && size >= 28
  const positions: CSSProperties[] = [
    { left: 0, top: 0, zIndex: 1 },
    { right: 0, top: 0, zIndex: 2 },
    { left: 0, bottom: 0, zIndex: 3 },
    { right: 0, bottom: 0, zIndex: 4 },
  ]

  return (
    <span
      className={`relative inline-block shrink-0 select-none ${className}`}
      style={{ width: `${size}px`, height: `${size}px` }}
    >
      {(showOverflowNumber ? visible.slice(0, 3) : visible).map((m, idx) => (
        <span
          key={m.id}
          className={`absolute ${m.avatar.kind === 'mascot' ? '' : 'rounded-full'}`}
          style={itemStyle(m, idx, positions[idx])}
        >
          <BotAvatar
            avatar={m.avatar}
            color={m.color ?? undefined}
            paused={m.paused}
            size={face}
            halo={useSvgHalo}
            roundedFull
          />
        </span>
      ))}
      {showOverflowNumber && (
        <span
          className="absolute bottom-0 right-0 z-[4] flex items-center justify-center rounded-full bg-[var(--theme-surface-muted)] font-semibold tabular-nums text-[var(--text-muted)]"
          style={{
            width: `${face}px`,
            height: `${face}px`,
            fontSize: `${Math.max(9, Math.round(face * 0.44))}px`,
            boxShadow: '0 0 0 1.5px var(--theme-surface)',
          }}
        >
          +{extraCount}
        </span>
      )}
    </span>
  )
}

/**
 * Horizontal overlapping avatar stack used in the Group Chat header and empty-room hero.
 * Mascots rely on their silhouette-hugging `halo` SVG stroke instead of a circular background disc!
 */
export function BotGroupAvatarStack({
  members,
  avatarSize = 22,
  maxVisible = 5,
  className = '',
}: {
  members: readonly BotGroupAvatarMember[]
  avatarSize?: number
  maxVisible?: number
  className?: string
}) {
  const shown = members.slice(0, maxVisible)
  const extra = Math.max(0, members.length - shown.length)
  const overlap = Math.max(4, Math.round(avatarSize * 0.2))

  return (
    <span className={`inline-flex shrink-0 select-none items-center ${className}`}>
      {shown.map((m, idx) => {
        const isMascot = m.avatar.kind === 'mascot'
        return (
          <span
            key={m.id}
            title={m.name}
            className={`relative inline-flex ${isMascot ? '' : 'rounded-full bg-[var(--theme-surface)]'}`}
            style={{
              marginLeft: idx === 0 ? 0 : `-${overlap}px`,
              zIndex: idx + 1,
              boxShadow: isMascot ? undefined : '0 0 0 2px var(--theme-surface)',
            }}
          >
            <BotAvatar
              avatar={m.avatar}
              color={m.color ?? undefined}
              paused={m.paused}
              size={avatarSize}
              halo
              roundedFull
            />
          </span>
        )
      })}
      {extra > 0 && (
        <span
          className="relative inline-flex items-center justify-center rounded-full bg-[var(--theme-surface-muted)] font-semibold tabular-nums text-[var(--text-muted)]"
          style={{
            width: `${avatarSize}px`,
            height: `${avatarSize}px`,
            marginLeft: `-${overlap}px`,
            zIndex: shown.length + 1,
            fontSize: `${Math.max(10, Math.round(avatarSize * 0.42))}px`,
            boxShadow: '0 0 0 2px var(--theme-surface)',
          }}
        >
          +{extra}
        </span>
      )}
    </span>
  )
}
