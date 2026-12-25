import { act, fireEvent, render, screen } from '@testing-library/react'
import { convertFileSrc } from '@tauri-apps/api/core'
import type * as TauriCore from '@tauri-apps/api/core'
import { afterEach, describe, expect, it, vi } from 'vitest'
import * as runtime from '../environment-runtime/public/index'
import { selectEnvironmentView } from '../api/environmentView'
import { api } from '../api/tauri'
import { htmlRenderReferenceFromToolCall, isPresentationToolCall } from './artifactPresentation'
import { MessageBubble } from './MessageBubble'
import type { ChatMessage, ToolCallRecord } from './types'

vi.mock('@tauri-apps/api/core', async (importOriginal) => ({
  ...await importOriginal<typeof TauriCore>(),
  convertFileSrc: vi.fn((path: string, protocol?: string) => `${protocol}://localhost/${encodeURIComponent(path)}`),
}))

const attachmentId = 'htmlrender-12345678-1234-1234-1234-123456789abc'
const message: ChatMessage = {
  id: 'html-delivery', role: 'assistant', timestamp: 1, content: 'Final answer', stream_outcome: 'completed',
  tool_calls: [
    { id: 'read', name: 'read_file', source: 'native', status: 'completed' },
    { id: 'render', name: 'mcp__Kivio-server__html_render', source: 'external_cli', status: 'completed',
      structured_content: { type: 'html_render', attachmentId, title: 'Interactive chart', height: 480 } },
    { id: 'preview', name: 'mcp__Kivio-server__html_preview', source: 'external_cli', status: 'completed' },
  ],
  segments: [
    { id: 'read-segment', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'read' },
    { id: 'render-segment', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: 'render' },
    { id: 'preview-segment', kind: 'tool', phase: 'tool_loop', order: 2, tool_call_id: 'preview' },
    { id: 'answer', kind: 'text', phase: 'plain', order: 3, text: 'Final answer' },
  ],
}

afterEach(() => vi.restoreAllMocks())

describe('HTML render timeline', () => {
  it('shows text while a mounted remote page is waiting for its signed URL', async () => {
    vi.mocked(convertFileSrc).mockReturnValueOnce('')
    let finish!: (url: string) => void
    const sign = vi.spyOn(runtime, 'resolveSignedEnvironmentAssetUrl')
      .mockImplementation(() => new Promise(resolve => { finish = resolve }))
    render(<MessageBubble message={message} conversationId="conv_1" />)
    expect(screen.getByText('Final answer')).toBeVisible()
    expect(screen.queryByTitle('Interactive chart')).toBeNull()
    expect(sign).toHaveBeenCalledWith('render/conv_1/' + attachmentId, { protocol: 'kivio-preview' })
    finish('https://test.invalid/preview?proof=test')
    expect(await screen.findByTitle('Interactive chart')).toHaveAttribute('src', expect.stringContaining('proof=test'))
  })

  it('replaces a mounted page signature after reconnecting to the same host', async () => {
    selectEnvironmentView('win', false, {})
    vi.mocked(convertFileSrc).mockReturnValueOnce('https://test.invalid/preview?proof=first')
      .mockReturnValueOnce('https://test.invalid/preview?proof=second')
    const view = render(<MessageBubble message={message} conversationId="conv_1" />)
    try {
      expect(screen.getByTitle('Interactive chart')).toHaveAttribute('src', expect.stringContaining('proof=first'))
      act(() => selectEnvironmentView('win', false, {}))
      expect(screen.getByTitle('Interactive chart')).toHaveAttribute('src', expect.stringContaining('proof=second'))
    } finally {
      view.unmount()
      selectEnvironmentView('', true)
    }
  })

  it('shows completed external CLI pages outside Work at their timeline position', () => {
    const open = vi.spyOn(api, 'openHtmlRender').mockResolvedValue()
    const { container } = render(<MessageBubble message={message} conversationId="conv_1" />)
    const frame = screen.getByTitle('Interactive chart') as HTMLIFrameElement
    const work = screen.getByRole('button', { name: /^Worked/ })
    const answer = screen.getByText('Final answer')
    expect(frame.getAttribute('src')).toContain(`kivio-preview://localhost/${encodeURIComponent(`render/conv_1/${attachmentId}`)}#kivio-theme=`)
    expect(convertFileSrc).toHaveBeenCalledWith(`render/conv_1/${attachmentId}`, 'kivio-preview')
    expect(frame.style.height).toBe('480px')
    expect(frame.closest('[aria-label="过程分组"]')).toBeNull()
    expect(work.compareDocumentPosition(frame) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(frame.compareDocumentPosition(answer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(work).toHaveAttribute('aria-expanded', 'false')
    fireEvent.click(work)
    const clusters = container.querySelectorAll<HTMLButtonElement>('[data-tool-call-cluster] > button')
    fireEvent.click(clusters[clusters.length - 1])
    expect(screen.getByText('Preview HTML').closest('[aria-label="过程分组"]')).not.toBeNull()
    expect(frame).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: '在浏览器打开' }))
    expect(open).toHaveBeenCalledWith('conv_1', attachmentId, expect.stringContaining('--chart-1:'))
  })

  it.each(['../other', 'htmlrender-../../private', 'htmlrender-12345678-1234-1234-1234-123456789abz'])(
    'does not build an unsafe URL or iframe for attachment ID %s', (invalid) => {
      vi.mocked(convertFileSrc).mockClear()
      const invalidMessage: ChatMessage = { ...message, tool_calls: message.tool_calls!.map(tool => tool.id === 'render'
        ? { ...tool, structured_content: { type: 'html_render', attachmentId: invalid, title: 'Unsafe', height: 480 } }
        : tool) }
      const { container } = render(<MessageBubble message={invalidMessage} conversationId="conv_1" />)
      expect(container.querySelector('iframe')).toBeNull()
      expect(convertFileSrc).not.toHaveBeenCalled()
      expect(api.htmlRenderUrl('conv_1', invalid)).toBeNull()
    },
  )

  it('restores the measured inline height before a remounted row is measured at the same width', () => {
    let width = 720
    vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(function (this: Element) {
      return this instanceof HTMLIFrameElement ? width : 0
    })
    const mountHeights: string[] = []
    const mount = (conversationId = 'conv_1') => render(
      <div ref={(row) => {
        if (row) mountHeights.push(row.querySelector('iframe')!.style.height)
      }}>
        <MessageBubble message={message} conversationId={conversationId} />
      </div>,
    )
    const first = mount()
    const frame = screen.getByTitle('Interactive chart') as HTMLIFrameElement
    fireEvent(window, new MessageEvent('message', {
      source: frame.contentWindow, data: { kivioHtmlPreview: 'height', value: 938 },
    }))
    expect(frame.style.height).toBe('938px')
    first.unmount()
    mount().unmount()
    mount('conv_2').unmount()
    width = 400
    mount().unmount()
    expect(mountHeights).toEqual(['480px', '938px', '480px', '480px'])
  })

  it('rejects invalid conversation IDs before building a URL', () => {
    vi.mocked(convertFileSrc).mockClear()
    expect(api.htmlRenderUrl('conv_../other', attachmentId)).toBeNull()
    expect(convertFileSrc).not.toHaveBeenCalled()
  })

  it('forwards interactive prompt actions from html_render pages to onSendPrompt', () => {
    const onSendPrompt = vi.fn()
    Object.defineProperty(navigator, 'userActivation', { configurable: true, value: { isActive: true } })
    render(<MessageBubble message={message} conversationId="conv_1" onSendPrompt={onSendPrompt} />)
    const frame = screen.getByTitle('Interactive chart') as HTMLIFrameElement
    window.dispatchEvent(new MessageEvent('message', {
      source: frame.contentWindow,
      data: { kivioHtmlPreview: 'prompt', value: 'Drill into October revenue' },
    }))
    expect(onSendPrompt).toHaveBeenCalledWith('Drill into October revenue')
  })

  it('renders SEP-1865 mcp_app tool results inline outside Work', async () => {
    const load = vi.spyOn(api, 'loadMcpAppResource').mockResolvedValue({
      previewId: 'mcp-app-1',
      url: 'kivio-preview://localhost/mcp-app-1',
      mimeType: 'text/html;profile=mcp-app',
      prefersBorder: true,
    })
    const release = vi.spyOn(api, 'releaseHtmlPreview').mockResolvedValue()
    const mcpMessage: ChatMessage = {
      id: 'mcp-app-msg',
      role: 'assistant',
      timestamp: 2,
      content: 'Here is the dashboard',
      stream_outcome: 'completed',
      tool_calls: [
        {
          id: 'app-tool',
          name: 'weather_widget',
          source: 'mcp',
          server_id: 'srv-weather',
          status: 'completed',
          structured_content: {
            type: 'mcp_app',
            serverId: 'srv-weather',
            toolName: 'weather_widget',
            resourceUri: 'ui://weather/widget',
            title: 'Beijing Weather',
            toolResult: { content: [{ type: 'text', text: '22C' }] },
          },
        },
      ],
      segments: [
        { id: 'seg-app', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'app-tool' },
        { id: 'seg-text', kind: 'text', phase: 'plain', order: 1, text: 'Here is the dashboard' },
      ],
    }
    const { unmount } = render(<MessageBubble message={mcpMessage} conversationId="conv_1" />)
    const frame = await screen.findByTitle('Beijing Weather')
    expect(load).toHaveBeenCalledWith({
      conversationId: 'conv_1',
      originToolCallId: 'app-tool',
      serverId: 'srv-weather',
      resourceUri: 'ui://weather/widget',
    })
    expect(frame.closest('[aria-label="过程分组"]')).toBeNull()
    unmount()
    expect(release).toHaveBeenCalledWith('mcp-app-1')
  })

  it('promotes Antigravity MCP Tool tool_call html_render records to inline presentation', () => {
    const promotedAttachmentId = 'htmlrender-e02172b9-42e0-4e4b-ab40-405229c06abd'
    const promotedTitle = 'Dsivio × Pi 插件与原生扩展分层架构'
    const agyHtmlTool: ToolCallRecord = {
      id: 'agy-html-render',
      name: 'MCP Tool tool_call',
      source: 'external_cli',
      status: 'completed',
      structured_content: {
        type: 'html_render',
        attachmentId: promotedAttachmentId,
        title: promotedTitle,
        height: 1360,
      },
    }
    expect(isPresentationToolCall(agyHtmlTool)).toBe(true)
    expect(htmlRenderReferenceFromToolCall(agyHtmlTool)).toEqual({
      attachmentId: promotedAttachmentId,
      title: promotedTitle,
      height: 1360,
    })

    const agyMessage: ChatMessage = {
      id: 'agy-html-delivery',
      role: 'assistant',
      timestamp: 3,
      content: '已生成架构图',
      stream_outcome: 'completed',
      tool_calls: [agyHtmlTool],
      segments: [
        { id: 'seg-agy-render', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'agy-html-render' },
        { id: 'seg-agy-text', kind: 'text', phase: 'plain', order: 1, text: '已生成架构图' },
      ],
    }
    render(<MessageBubble message={agyMessage} conversationId="conv_1" />)
    const frame = screen.getByTitle(promotedTitle) as HTMLIFrameElement
    expect(frame.style.height).toBe('1360px')
    expect(frame.closest('[aria-label="过程分组"]')).toBeNull()
    expect(convertFileSrc).toHaveBeenCalledWith(`render/conv_1/${promotedAttachmentId}`, 'kivio-preview')
  })
})
