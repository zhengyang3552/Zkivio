import { createContext } from 'react'
import type { LinkedPullRequest } from '../../api/dockContracts'

export const PullWatchContext = createContext<{
  watching: ReadonlySet<number>
  assignments: ReadonlyMap<number, LinkedPullRequest['ci']>
  allowCiBot: boolean
  toggle: (number: number, watching: boolean, ciBotId?: string) => Promise<void>
} | null>(null)
