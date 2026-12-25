import { useEffect, useState } from 'react'
import { invokeOnEnvironment } from '../../environment-runtime/public/index'
import type { DeviceDirectory } from './DeviceWorkbenchData'
import type { ConversationSearchHit, ConversationSearchScope } from '../types'

function scopeFor(host: DeviceDirectory, scope: string): ConversationSearchScope | undefined {
  const data = host.snapshot
  switch (scope) {
    case 'all': return undefined
    case 'bots': return { kind: 'bots', home_ids: data?.bots.flatMap(b => b.homeConversationId ? [b.homeConversationId] : []) ?? [] }
    case 'projects': return { kind: 'projects', project_ids: data?.projects.map(p => p.id) ?? [] }
    case 'sets': return { kind: 'sets', ids: data?.sets.map(s => s.id) ?? [] }
    case 'pinned': return { kind: 'pinned' }
    case 'active': return { kind: 'ids', ids: [
      ...new Set([...host.pending.map(p => p.conversationId), ...(data?.threads ?? [])
        .filter(t => t.status === 'running' || t.status === 'preparing').map(t => t.id)]),
    ] }
    default: return { kind: 'ids', ids: [] }
  }
}

interface Query { id: string; scope?: ConversationSearchScope }
type Result = { query: string; hits: ConversationSearchHit[] | null }

// Only reissue the query when its targets or scope actually change, not on
// each sidebar refresh. Keep slow or offline hosts independent of local hits.
export function useDeviceSearch(devices: readonly DeviceDirectory[], query: string, scope: string, attempt: number) {
  const sources = query && !scope.includes(':') ? devices : []
  const targets = JSON.stringify(sources.filter(d => d.online)
    .map(d => ({ id: d.environmentId, scope: scopeFor(d, scope) })))
  const key = JSON.stringify([targets, query, scope, attempt])
  const [results, setResults] = useState<Map<string, Result>>(new Map())
  useEffect(() => {
    if (!query || targets === '[]') return
    let cancelled = false
    const timer = window.setTimeout(() => {
      for (const target of JSON.parse(targets) as Query[]) {
        const finish = (hits: ConversationSearchHit[] | null) => {
          if (!cancelled) setResults(prev => new Map(prev).set(target.id, { query: key, hits }))
        }
        void invokeOnEnvironment<{ success: boolean; conversations: ConversationSearchHit[] }>(
          target.id, 'chat_search_conversations', { query, scope: target.scope, limit: 30 },
        ).then(reply => finish(reply.success && Array.isArray(reply.conversations) ? reply.conversations : null))
          .catch(() => finish(null))
      }
    }, 160)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [key, targets, query])
  return sources.map(host => {
    const result = results.get(host.environmentId)
    const hits = result?.query === key ? result.hits : undefined
    const status = !host.online ? 'offline' : hits === undefined ? 'loading' : hits === null ? 'failed' : 'ready'
    const matches = new Map<string, { id: string; title: string; snippet?: string }>()
    for (const hit of hits ?? []) matches.set(hit.id, {
      id: hit.id, title: hit.title, snippet: hit.match_snippet ?? hit.matchSnippet ?? undefined,
    })
    if (scope === 'all') {
      const terms = query.toLowerCase().split(/\s+/)
      for (const row of host.snapshot?.threads ?? []) {
        if (row.archived || row.archivedAt != null || row.lineage?.relationshipToParent === 'subagent' || matches.has(row.id)) continue
        const text = [row.title, row.preview, row.model, host.snapshot?.projects.find(p => p.id === row.projectId)?.name,
          host.snapshot?.bots.find(b => b.id === row.botId)?.name].join(' ').toLowerCase()
        if (terms.every(t => text.includes(t))) matches.set(row.id, { id: row.id, title: row.title, snippet: row.preview })
        if (matches.size >= 30) break
      }
    }
    return { host, status, hits: [...matches.values()] }
  })
}
