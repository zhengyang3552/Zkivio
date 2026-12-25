import { createContext } from 'react'
import type { BotAvatar, BotDirectMessage, BotDirectMessageQuery } from '../../api/botContracts'

export type BotDirectHistoryTarget = Pick<BotDirectMessageQuery, 'botId' | 'peerBotId' | 'messageId'> & {
  peerName?: string
  peerAvatar?: BotAvatar
  peerColor?: string
  environmentId?: string
  environmentLabel?: string
  seedMessages?: BotDirectMessage[]
}

export const BotDirectHistoryContext = createContext<{
  conversationId: string | null
  botId: string | null
  active: BotDirectHistoryTarget | null
  close: () => void
  openTopic?: (conversationId: string, messageId: string) => void
  open: (target: BotDirectHistoryTarget, trigger: HTMLElement) => void
} | null>(null)
