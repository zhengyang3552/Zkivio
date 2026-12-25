const SOURCE_PREFIX = '#chat-quote/'
const SOURCE_EVENT = 'kivio:chat-quote-source'
const SEGMENT_SELECTOR = '[data-chat-reading-segment]'
const USER_TEXT_SELECTOR = '.chat-user-message-text'
let highlightedSelection: Range | undefined

export interface ChatQuoteSource {
  messageId: string
  scope: string
  start: number
  length: number
  prefix: string
  suffix: string
}

export type ChatQuote = string | { text: string; comment?: string; source?: ChatQuoteSource }

export function captureChatQuoteSource(message: Element, range: Range): ChatQuoteSource | undefined {
  const messageId = message.getAttribute('data-message-id')
  if (!messageId || messageId === 'streaming-assistant' || !message.contains(range.startContainer) || !message.contains(range.endContainer)) return
  const startElement = range.startContainer instanceof Element ? range.startContainer : range.startContainer.parentElement
  const block = startElement?.closest(`${SEGMENT_SELECTOR}, ${USER_TEXT_SELECTOR}`)
  const scope = block && message.contains(block) && block.contains(range.endContainer) ? block : message
  const selected = range.toString()
  if (!selected) return
  const before = range.cloneRange()
  before.selectNodeContents(scope)
  before.setEnd(range.startContainer, range.startOffset)
  const segmentId = scope.getAttribute('data-chat-reading-segment')
  return {
    messageId,
    scope: segmentId ? `segment:${segmentId}` : scope.matches(USER_TEXT_SELECTOR) ? 'user' : '',
    start: before.toString().length,
    length: selected.length,
    prefix: selected.slice(0, 32),
    suffix: selected.length > 32 ? selected.slice(-16) : '',
  }
}

export function formatChatQuote(quote: ChatQuote, sourceLabel: string, commentLabel: string): string {
  const { text, comment, source } = typeof quote === 'string' ? { text: quote } : quote
  const block = text.split('\n').map(line => `> ${line}`).join('\n')
  const link = source ? `\n[${sourceLabel}](${chatQuoteSourceHref(source)})` : ''
  return `${block}${link}${comment?.trim() ? `\n\n${commentLabel} ${comment.trim()}` : ''}`
}

export function chatQuoteSourceHref(source: ChatQuoteSource): string {
  return SOURCE_PREFIX + encodeURIComponent(JSON.stringify(source)).replaceAll('(', '%28').replaceAll(')', '%29')
}

export function parseChatQuoteSource(href: string): ChatQuoteSource | null | undefined {
  if (!href.startsWith(SOURCE_PREFIX)) return
  try {
    const source = JSON.parse(decodeURIComponent(href.slice(SOURCE_PREFIX.length))) as Partial<ChatQuoteSource> | null
    if (source && typeof source.messageId === 'string' && source.messageId
      && typeof source.scope === 'string' && typeof source.start === 'number'
      && Number.isSafeInteger(source.start) && source.start >= 0
      && typeof source.length === 'number' && Number.isSafeInteger(source.length) && source.length > 0
      && typeof source.prefix === 'string' && source.prefix.length > 0 && source.prefix.length <= source.length
      && typeof source.suffix === 'string' && source.suffix.length <= source.length) return source as ChatQuoteSource
  } catch {
    // A copied or edited fragment may be incomplete.
  }
  return null
}

export function resolveChatQuoteRange(message: Element, source: ChatQuoteSource): Range | undefined {
  const scope = source.scope === 'user' ? message.querySelector(USER_TEXT_SELECTOR)
    : source.scope.startsWith('segment:') ? Array.from(message.querySelectorAll(SEGMENT_SELECTOR)).find(
      element => element.getAttribute('data-chat-reading-segment') === source.scope.slice('segment:'.length),
    ) : message
  const text = scope?.textContent
  if (!scope || !text) return
  const matches = (start: number) => start + source.length <= text.length && text.startsWith(source.prefix, start)
    && text.endsWith(source.suffix, start + source.length)
  let offset = source.start
  if (!matches(offset)) {
    offset = -1
    for (let candidate = text.indexOf(source.prefix); candidate >= 0; candidate = text.indexOf(source.prefix, candidate + 1)) {
      if (!matches(candidate)) continue
      if (offset !== -1) return
      offset = candidate
    }
    if (offset === -1) return
  }

  const end = offset + source.length
  const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT)
  const range = document.createRange()
  let cursor = 0
  let started = false
  for (let node = walker.nextNode() as Text | null; node; node = walker.nextNode() as Text | null) {
    const next = cursor + node.length
    if (!started && offset < next) {
      range.setStart(node, offset - cursor)
      started = true
    }
    if (started && end <= next) {
      range.setEnd(node, end - cursor)
      return range
    }
    cursor = next
  }
}

export function requestChatQuoteSource(conversationId: string | null | undefined, source: ChatQuoteSource): boolean {
  if (!conversationId) return false
  return !window.dispatchEvent(new CustomEvent(SOURCE_EVENT, { detail: { conversationId, source }, cancelable: true }))
}

export function onChatQuoteSource(conversationId: string, reveal: (source: ChatQuoteSource) => boolean): () => void {
  const receive = (event: Event) => {
    const { detail } = event as CustomEvent<{ conversationId: string; source: ChatQuoteSource }>
    if (!event.defaultPrevented && detail?.conversationId === conversationId && reveal(detail.source)) event.preventDefault()
  }
  window.addEventListener(SOURCE_EVENT, receive)
  return () => window.removeEventListener(SOURCE_EVENT, receive)
}

export function isChatQuoteHighlightSelection(range: Range): boolean {
  return Boolean(highlightedSelection && range.startContainer === highlightedSelection.startContainer
    && range.startOffset === highlightedSelection.startOffset && range.endContainer === highlightedSelection.endContainer
    && range.endOffset === highlightedSelection.endOffset)
}

export function highlightChatQuoteRange(range: Range): (() => void) | undefined {
  let clearHighlight: () => void
  if (typeof Highlight !== 'undefined' && CSS.highlights) {
    const name = 'kivio-chat-quote'
    const highlight = new Highlight(range)
    CSS.highlights.set(name, highlight)
    clearHighlight = () => {
      if (CSS.highlights.get(name) === highlight) CSS.highlights.delete(name)
    }
  } else {
    const selection = window.getSelection()
    if (!selection) return
    // Older WebViews can paint the exact range with the native selection.
    highlightedSelection = range
    selection.removeAllRanges()
    selection.addRange(range)
    clearHighlight = () => {
      if (highlightedSelection !== range) return
      if (selection.rangeCount && isChatQuoteHighlightSelection(selection.getRangeAt(0))) selection.removeAllRanges()
      highlightedSelection = undefined
    }
  }
  const clear = () => {
    window.clearTimeout(timer)
    clearHighlight()
  }
  const timer = window.setTimeout(clear, 2400)
  return clear
}
