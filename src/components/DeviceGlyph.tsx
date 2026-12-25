import { Cloud, Laptop, Monitor, Server } from 'lucide-react'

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
