import type { BotGroupReplyMode, BotSummary } from '../../../api/botContracts'

export interface GroupMemberOption {
  botId: string
  name: string
  slug?: string | null
}

const EVERYONE_ALIASES = ['everyone', '所有人', '全体成员', '全体'] as const

function isWordAscii(ch: string | undefined): boolean {
  if (!ch) return false
  const code = ch.charCodeAt(0)
  return (
    (code >= 48 && code <= 57)
    || (code >= 65 && code <= 90)
    || (code >= 97 && code <= 122)
    || ch === '_'
    || ch === '-'
  )
}

function isMentionPrefixBoundary(prev: string | undefined): boolean {
  if (!prev) return true
  if (isWordAscii(prev) || prev === '/' || prev === '@' || prev === '.') return false
  return true
}

function isMentionSuffixBoundary(matched: string, next: string | undefined): boolean {
  if (!next) return true
  const endsWithAsciiWord = isWordAscii(matched[matched.length - 1])
  if (endsWithAsciiWord && (isWordAscii(next) || next === '/' || next === '.')) {
    return false
  }
  return true
}

/**
 * 与后端 `crates/kivio-work/src/bots/group_mentions.rs::blank_unaddressed_spans` 对齐：
 * 抹除 `<quoted_room_history>`、围栏代码块、行内代码、`>` 引用行、双引号引述与 `@/path` 文件引用，
 * 避免代码或引述文本误触发群内 `@点名`。
 */
export function blankUnaddressedSpans(text: string): string {
  if (!text) return ''
  let out = text.replace(/<quoted_room_history[\s\S]*?<\/quoted_room_history>/gi, (m) => ' '.repeat(m.length))

  const lines = out.split('\n')
  let inFence = false
  let fenceChar = ''
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    const trimmed = line.trimStart()
    const fenceMatch = /^(`{3,}|~{3,})/.exec(trimmed)
    if (fenceMatch) {
      const marker = fenceMatch[1][0]
      if (!inFence) {
        inFence = true
        fenceChar = marker
      } else if (marker === fenceChar) {
        inFence = false
        fenceChar = ''
      }
      lines[i] = ' '.repeat(line.length)
      continue
    }
    if (inFence || trimmed.startsWith('>')) {
      lines[i] = ' '.repeat(line.length)
    }
  }
  out = lines.join('\n')

  // 行内代码
  out = out.replace(/`[^`\n]+`/g, (m) => ' '.repeat(m.length))
  // 英文与中文双引号单行引述
  out = out.replace(/"[^"\n]{1,240}"/g, (m) => ' '.repeat(m.length))
  out = out.replace(/“[^”\n]{1,240}”/g, (m) => ' '.repeat(m.length))
  // `@/path` 或 `@./path` 文件引用
  out = out.replace(/@(?:\.{0,2}\/|[A-Za-z]:\\)\S+/g, (m) => ' '.repeat(m.length))

  return out
}

export function parseGroupMentions(
  text: string,
  members: readonly GroupMemberOption[],
): { everyone: boolean; botIds: string[] } {
  const cleaned = blankUnaddressedSpans(text)
  if (!cleaned.includes('@') && !cleaned.includes('＠')) {
    return { everyone: false, botIds: [] }
  }

  const candidates: Array<{ token: string; tokenLower: string; kind: 'everyone' | 'bot'; botId?: string }> = []
  for (const alias of EVERYONE_ALIASES) {
    candidates.push({ token: alias, tokenLower: alias.toLowerCase(), kind: 'everyone' })
  }
  for (const member of members) {
    const name = member.name.trim()
    if (name) {
      candidates.push({ token: name, tokenLower: name.toLowerCase(), kind: 'bot', botId: member.botId })
    }
    const slug = member.slug?.trim()
    if (slug && slug.toLowerCase() !== name.toLowerCase()) {
      candidates.push({ token: slug, tokenLower: slug.toLowerCase(), kind: 'bot', botId: member.botId })
    }
  }
  candidates.sort((a, b) => b.token.length - a.token.length)

  const lower = cleaned.toLowerCase()
  let everyone = false
  const botIds: string[] = []
  const seen = new Set<string>()

  let i = 0
  while (i < cleaned.length) {
    const ch = cleaned[i]
    if (ch !== '@' && ch !== '＠') {
      i += 1
      continue
    }
    const prev = i > 0 ? cleaned[i - 1] : undefined
    if (!isMentionPrefixBoundary(prev)) {
      i += 1
      continue
    }
    const afterAt = i + 1
    let matchedLen = 0
    for (const cand of candidates) {
      if (!cand.tokenLower) continue
      if (!lower.startsWith(cand.tokenLower, afterAt)) continue
      const endPos = afterAt + cand.token.length
      const next = endPos < cleaned.length ? cleaned[endPos] : undefined
      if (!isMentionSuffixBoundary(cand.token, next)) continue
      if (cand.kind === 'everyone') {
        everyone = true
      } else if (cand.botId && !seen.has(cand.botId)) {
        seen.add(cand.botId)
        botIds.push(cand.botId)
      }
      matchedLen = cand.token.length
      break
    }
    i = matchedLen > 0 ? afterAt + matchedLen : afterAt
  }

  return { everyone, botIds }
}

export function parseGroupCompactCommand(
  text: string,
): { isCompact: boolean; instructions: string | null } {
  const trimmed = text.trim()
  if (!trimmed.toLowerCase().startsWith('/compact')) {
    return { isCompact: false, instructions: null }
  }
  const rest = trimmed.slice('/compact'.length)
  if (rest && !/^\s/.test(rest)) {
    return { isCompact: false, instructions: null }
  }
  const instructions = rest.trim()
  return {
    isCompact: true,
    instructions: instructions.length > 0 ? instructions : null,
  }
}

export interface GroupDraftAudience {
  isCompact: boolean
  compactInstructions: string | null
  explicitMention: boolean
  everyone: boolean
  botIds: string[]
}

export function computeGroupDraftAudience(
  text: string,
  members: readonly GroupMemberOption[],
  replyMode: BotGroupReplyMode,
): GroupDraftAudience {
  const compact = parseGroupCompactCommand(text)
  const mentions = parseGroupMentions(compact.isCompact ? (compact.instructions ?? '') : text, members)
  const allIds = members.map((m) => m.botId)

  if (mentions.everyone) {
    return {
      isCompact: compact.isCompact,
      compactInstructions: compact.instructions,
      explicitMention: true,
      everyone: true,
      botIds: allIds,
    }
  }
  if (mentions.botIds.length > 0) {
    return {
      isCompact: compact.isCompact,
      compactInstructions: compact.instructions,
      explicitMention: true,
      everyone: false,
      botIds: mentions.botIds,
    }
  }

  // `/compact` 未显式点名时，如果群默认不是单个 bot，则压缩所有席位
  if (compact.isCompact) {
    if (replyMode.kind === 'bot' && allIds.includes(replyMode.botId)) {
      return {
        isCompact: true,
        compactInstructions: compact.instructions,
        explicitMention: false,
        everyone: false,
        botIds: [replyMode.botId],
      }
    }
    return {
      isCompact: true,
      compactInstructions: compact.instructions,
      explicitMention: false,
      everyone: true,
      botIds: allIds,
    }
  }

  if (replyMode.kind === 'all') {
    return {
      isCompact: false,
      compactInstructions: null,
      explicitMention: false,
      everyone: true,
      botIds: allIds,
    }
  }
  if (replyMode.kind === 'bot') {
    const target = allIds.includes(replyMode.botId) ? [replyMode.botId] : (allIds[0] ? [allIds[0]] : [])
    return {
      isCompact: false,
      compactInstructions: null,
      explicitMention: false,
      everyone: false,
      botIds: target,
    }
  }
  return {
    isCompact: false,
    compactInstructions: null,
    explicitMention: false,
    everyone: false,
    botIds: [],
  }
}

export function formatGroupAudienceLabel(
  audience: GroupDraftAudience,
  members: readonly GroupMemberOption[],
  zh: boolean,
): string {
  const nameById = new Map(members.map((m) => [m.botId, m.name]))
  const names = audience.botIds.map((id) => nameById.get(id)).filter(Boolean) as string[]
  if (audience.isCompact) {
    if (names.length === members.length && members.length > 0) {
      return zh ? '将压缩全部成员席位上下文' : 'Will compact all member contexts'
    }
    return zh
      ? `将压缩上下文：${names.map((n) => `@${n}`).join('、')}`
      : `Will compact: ${names.map((n) => `@${n}`).join(', ')}`
  }
  if (names.length === 0) {
    return zh ? '仅记录发言（使用 @成员 唤醒回复）' : 'Post without waking bots (use @name to wake)'
  }
  if (names.length === members.length && members.length > 1) {
    return zh
      ? `全部 ${names.length} 位成员将并行回复`
      : `All ${names.length} members will reply`
  }
  return zh
    ? `将唤醒：${names.map((n) => `@${n}`).join('、')}`
    : `Will wake: ${names.map((n) => `@${n}`).join(', ')}`
}

export function detectActiveMentionQuery(
  text: string,
  caretIndex: number,
): { start: number; end: number; query: string } | null {
  const safeCaret = Math.max(0, Math.min(caretIndex, text.length))
  const before = text.slice(0, safeCaret)
  let atPos = -1
  for (let i = before.length - 1; i >= 0; i--) {
    const ch = before[i]
    if (ch === '@' || ch === '＠') {
      const prev = i > 0 ? before[i - 1] : undefined
      if (isMentionPrefixBoundary(prev)) {
        atPos = i
      }
      break
    }
    if (ch === '\n' || ch === '\r' || ch === ' ' || ch === '\t') {
      break
    }
  }
  if (atPos < 0) return null
  const query = before.slice(atPos + 1)
  if (query.startsWith('/') || query.startsWith('./') || query.startsWith('../')) return null
  return { start: atPos, end: safeCaret, query }
}

export function applyMentionInsertion(
  text: string,
  range: { start: number; end: number },
  mentionName: string,
): { text: string; caret: number } {
  const before = text.slice(0, range.start)
  const after = text.slice(range.end)
  const needsSpace = !after.startsWith(' ')
  const inserted = `@${mentionName}${needsSpace ? ' ' : ''}`
  return {
    text: `${before}${inserted}${after}`,
    caret: before.length + inserted.length,
  }
}

export function prefixDraftWithMention(draft: string, botName: string): string {
  const token = `@${botName}`
  if (draft.includes(token)) return draft
  const trimmed = draft.trimStart()
  return trimmed ? `${token} ${trimmed}` : `${token} `
}

export function suggestGroupName(
  pickedBots: readonly Pick<BotSummary, 'name'>[],
  zh: boolean,
): string {
  const names = pickedBots.map((b) => b.name.trim()).filter(Boolean)
  if (names.length === 0) return ''
  if (names.length <= 3) {
    return names.join(zh ? ' · ' : ' & ')
  }
  const head = names.slice(0, 2).join(zh ? '、' : ', ')
  return zh ? `${head} 等 ${names.length} 位` : `${head} +${names.length - 2}`
}
