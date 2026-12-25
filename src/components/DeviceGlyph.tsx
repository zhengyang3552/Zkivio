import { useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { Cloud, Laptop, Monitor, Server } from 'lucide-react'

export interface DeviceVisual {
  color: string
  pattern: number
  index: number
}

// 8 balanced, distinct device accent colors (avoids harsh neon & system error reds).
const DEVICE_PALETTE = [
  '#3B82F6', // cobalt blue
  '#10B981', // emerald teal
  '#F59E0B', // amber ochre
  '#8B5CF6', // violet indigo
  '#EC4899', // rose pink
  '#06B6D4', // cyan sky
  '#F97316', // warm tangerine
  '#6366F1', // periwinkle
] as const

function hashEnvironmentId(id: string): number {
  let h = 2166136261
  for (let i = 0; i < id.length; i++) {
    h ^= id.charCodeAt(i)
    h = Math.imul(h, 16777619)
  }
  return h >>> 0
}

/**
 * Deterministically assigns a unique color + geometric emblem slot for each device.
 * When `allIds` is provided, collisions are greedily resolved in sorted order so 2–8
 * devices are guaranteed to have distinct colors and patterns.
 */
function resolveDeviceVisual(
  environmentId: string,
  allIds?: readonly string[],
): DeviceVisual {
  const n = DEVICE_PALETTE.length
  const cleanId = environmentId.trim() || 'local'
  if (!allIds || allIds.length <= 1) {
    const idx = hashEnvironmentId(cleanId) % n
    return { color: DEVICE_PALETTE[idx], pattern: idx, index: idx }
  }
  const unique = Array.from(new Set(allIds.map(id => id.trim() || 'local'))).sort()
  if (!unique.includes(cleanId)) unique.push(cleanId)
  const used = new Set<number>()
  let assigned = hashEnvironmentId(cleanId) % n
  for (const id of unique) {
    let slot = hashEnvironmentId(id) % n
    if (used.size < n) {
      while (used.has(slot)) slot = (slot + 1) % n
      used.add(slot)
    }
    if (id === cleanId) {
      assigned = slot
      break
    }
  }
  return { color: DEVICE_PALETTE[assigned], pattern: assigned, index: assigned }
}

function DevicePatternSvg({ pattern, size }: { pattern: number; size: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      aria-hidden="true"
      className="shrink-0"
    >
      {pattern === 0 ? (
        // Four-point diamond prism
        <path
          d="M8 1.75L10.05 5.95L14.25 8L10.05 10.05L8 14.25L5.95 10.05L1.75 8L5.95 5.95L8 1.75Z"
          fill="currentColor"
        />
      ) : pattern === 1 ? (
        // Crisp hexagon with center core
        <>
          <path
            d="M8 1.75L13.2 4.75V11.25L8 14.25L2.8 11.25V4.75L8 1.75Z"
            stroke="currentColor"
            strokeWidth="1.65"
            strokeLinejoin="round"
          />
          <circle cx="8" cy="8" r="2.2" fill="currentColor" />
        </>
      ) : pattern === 2 ? (
        // 2x2 rounded grid
        <>
          <rect x="2.5" y="2.5" width="4.6" height="4.6" rx="1.4" fill="currentColor" />
          <rect x="8.9" y="2.5" width="4.6" height="4.6" rx="1.4" fill="currentColor" fillOpacity="0.45" />
          <rect x="2.5" y="8.9" width="4.6" height="4.6" rx="1.4" fill="currentColor" fillOpacity="0.45" />
          <rect x="8.9" y="8.9" width="4.6" height="4.6" rx="1.4" fill="currentColor" />
        </>
      ) : pattern === 3 ? (
        // Orbital ring + core
        <>
          <circle cx="8" cy="8" r="5.25" stroke="currentColor" strokeWidth="1.65" />
          <circle cx="8" cy="8" r="2.15" fill="currentColor" />
        </>
      ) : pattern === 4 ? (
        // Optically centered rounded delta prism
        <path
          d="M8 2.95L13.45 12.45C13.76 13 13.36 13.7 12.72 13.7H3.28C2.64 13.7 2.24 13 2.55 12.45L8 2.95Z"
          fill="currentColor"
        />
      ) : pattern === 5 ? (
        // 4-petal geometric clover
        <>
          <circle cx="8" cy="4.4" r="2.4" fill="currentColor" />
          <circle cx="8" cy="11.6" r="2.4" fill="currentColor" />
          <circle cx="4.4" cy="8" r="2.4" fill="currentColor" fillOpacity="0.65" />
          <circle cx="11.6" cy="8" r="2.4" fill="currentColor" fillOpacity="0.65" />
        </>
      ) : pattern === 6 ? (
        // Stacked twin horizon bars
        <>
          <rect x="2.2" y="3.2" width="11.6" height="3.4" rx="1.7" fill="currentColor" />
          <rect x="2.2" y="9.4" width="11.6" height="3.4" rx="1.7" fill="currentColor" fillOpacity="0.55" />
        </>
      ) : (
        // Rounded shield-square with inner cutout
        <>
          <rect x="2.5" y="2.5" width="11" height="11" rx="3.2" stroke="currentColor" strokeWidth="1.65" />
          <rect x="6" y="6" width="4" height="4" rx="1.1" fill="currentColor" />
        </>
      )}
    </svg>
  )
}

/** Tinted squircle badge showing a device's unique color & geometric pattern. */
export function DeviceEmblem({
  environmentId,
  allIds,
  label,
  online = true,
  size = 20,
  hitSize,
  showTooltip = false,
  tooltipSide = 'bottom',
  focusable = true,
  className = '',
  testId,
}: {
  environmentId: string
  allIds?: readonly string[]
  label?: string
  online?: boolean
  size?: number
  hitSize?: number
  showTooltip?: boolean
  tooltipSide?: 'bottom' | 'right'
  focusable?: boolean
  className?: string
  testId?: string
}) {
  const visual = resolveDeviceVisual(environmentId, allIds)
  const glyphSize = Math.max(10, Math.round(size * 0.6))
  const radius = Math.max(5, Math.round(size * 0.3))
  const hostRef = useRef<HTMLSpanElement>(null)
  const [tipPos, setTipPos] = useState<{ left: number; top: number } | null>(null)

  const openTip = useCallback(() => {
    if (!showTooltip || !label || !hostRef.current) return
    const rect = hostRef.current.getBoundingClientRect()
    if (tooltipSide === 'right') {
      setTipPos({ left: rect.right + 8, top: rect.top + rect.height / 2 })
    } else {
      setTipPos({ left: rect.left + rect.width / 2, top: rect.bottom + 6 })
    }
  }, [label, showTooltip, tooltipSide])

  const closeTip = useCallback(() => setTipPos(null), [])

  useEffect(() => {
    if (!tipPos) return
    const hide = () => setTipPos(null)
    window.addEventListener('scroll', hide, true)
    window.addEventListener('resize', hide)
    return () => {
      window.removeEventListener('scroll', hide, true)
      window.removeEventListener('resize', hide)
    }
  }, [tipPos])

  const badge = (
    <span
      className={`inline-flex shrink-0 items-center justify-center select-none ${online ? '' : 'opacity-45'}`}
      style={{
        width: size,
        height: size,
        borderRadius: radius,
        color: visual.color,
        backgroundColor: `color-mix(in srgb, ${visual.color} 14%, transparent)`,
        boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${visual.color} 26%, transparent)`,
      }}
    >
      <DevicePatternSvg pattern={visual.pattern} size={glyphSize} />
    </span>
  )

  return (
    <>
      <span
        ref={hostRef}
        data-testid={testId}
        data-device-id={environmentId}
        data-device-color={visual.color}
        role={label ? 'img' : undefined}
        aria-label={label}
        aria-hidden={label ? undefined : true}
        title={showTooltip ? undefined : label}
        tabIndex={showTooltip && label && focusable ? 0 : undefined}
        onMouseEnter={openTip}
        onMouseLeave={closeTip}
        onFocus={openTip}
        onBlur={closeTip}
        className={`inline-flex shrink-0 items-center justify-center select-none outline-none ${hitSize ? 'kv-device-trigger' : ''} ${className}`}
        style={hitSize ? { width: hitSize, height: hitSize } : undefined}
      >
        {badge}
      </span>
      {showTooltip && label && tipPos && typeof document !== 'undefined' && createPortal(
        <span
          role="tooltip"
          className={`kv-device-tooltip kv-device-tooltip--${tooltipSide}`}
          style={{ left: tipPos.left, top: tipPos.top }}
        >
          <span
            className="kv-device-tooltip__dot"
            style={
              online
                ? { backgroundColor: visual.color }
                : { border: `1.5px solid ${visual.color}`, backgroundColor: 'transparent' }
            }
            aria-hidden="true"
          />
          <span className="truncate">{label}</span>
        </span>,
        document.body,
      )}
    </>
  )
}

/** Compact corner dot for sidebar project/set folders. Solid when online, hollow ring when offline. */
export function DeviceColorDot({
  environmentId,
  allIds,
  label,
  online = true,
  className = '',
  testId,
}: {
  environmentId: string
  allIds?: readonly string[]
  label?: string
  online?: boolean
  className?: string
  testId?: string
}) {
  const visual = resolveDeviceVisual(environmentId, allIds)
  return (
    <span
      data-testid={testId}
      data-device-id={environmentId}
      data-device-color={visual.color}
      data-device-online={online ? 'true' : 'false'}
      role={label ? 'img' : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      title={label}
      className={`pointer-events-none absolute -bottom-[1.5px] -right-[2px] block rounded-full ${online ? 'size-[6px]' : 'size-[6.5px]'} ${className}`}
      style={
        online
          ? {
              backgroundColor: visual.color,
              boxShadow: '0 0 0 1.5px var(--kv-row-bg, var(--theme-surface-soft))',
            }
          : {
              backgroundColor: 'var(--kv-row-bg, var(--theme-surface-soft))',
              border: `1.75px solid ${visual.color}`,
              boxShadow: '0 0 0 1px var(--kv-row-bg, var(--theme-surface-soft))',
            }
      }
    />
  )
}

// Use only the host-reported machine. Older hosts can send an Apple model identifier.
export function MachineGlyph({ machine, size = 14 }: { machine?: string; size?: number }) {
  const kind = typeof machine === 'string' ? machine.trim().toLowerCase() : ''
  const Icon = kind === 'laptop' || kind.startsWith('macbook') ? Laptop
    : kind === 'cloud' ? Cloud
      : kind === 'server' ? Server
        : Monitor
  return <Icon size={size} strokeWidth={1.75} aria-hidden="true" className="shrink-0" />
}

type DeviceKind = 'PrimaryLocal' | 'Direct' | 'KivioLink' | 'Ssh' | 'workspace'

// Connection symbols describe the route, never infer the OS from the device name.
export function DeviceGlyph({ kind = 'workspace', size = 24 }: { kind?: DeviceKind; size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor"
      aria-hidden="true" strokeWidth={1.65} strokeLinecap="round" strokeLinejoin="round" className="shrink-0">
      {kind === 'workspace' ? <>
        <rect x="2" y="4" width="16" height="12" rx="2.5" fill="currentColor" fillOpacity=".1" />
        <path d="M6 20h6m-3-4v4" />
        <rect x="14" y="9" width="8" height="12" rx="2" fill="var(--theme-surface)" />
        <path d="M17.5 18.5h1" />
      </> : kind === 'KivioLink' ? <>
        <path d="M7 18a5 5 0 0 1-1-9.9 6.4 6.4 0 0 1 12.2 1.5A4.2 4.2 0 0 1 18 18Z" fill="currentColor" fillOpacity=".12" />
        <path d="m9 13 3-3 3 3m-3-3v5" />
      </> : kind === 'PrimaryLocal' ? <>
        <rect x="4" y="4" width="16" height="12" rx="2" fill="currentColor" fillOpacity=".13" />
        <path d="M4 16 2 19c0 .6.5 1 1.5 1h17c1 0 1.5-.4 1.5-1l-2-3m-10-3h4" />
      </> : <>
        <rect x="2" y="3.5" width="20" height="14" rx="2.5" fill="currentColor" fillOpacity=".12" />
        {kind === 'Ssh' && <path d="m7 8 3 2.5L7 13m6 0h4" />}
        <path d="M8 21h8m-4-3.5V21" />
      </>}
    </svg>
  )
}
