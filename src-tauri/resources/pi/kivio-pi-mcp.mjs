import * as NodeCrypto from 'node:crypto'
import * as NodeFSP from 'node:fs/promises'
import * as NodeOS from 'node:os'
import * as NodePath from 'node:path'
import * as NodeURL from 'node:url'

const PROTOCOL = '2025-11-25'
const READ_ONLY_TOOLS = new Set(['read', 'grep', 'find', 'ls'])
const FILE_CHANGE_TOOLS = new Set(['edit', 'write'])
const BUILTIN_TOOL_SEARCH_PATHS = new Set(['builtin:tool-search', '<builtin:tool-search>'])
const ANTHROPIC_FAST_MODE_MODELS = new Set([
  'claude-opus-5-6',
  'claude-opus-5-5',
  'claude-fable-5-2',
  'claude-mythos-5-2',
])

function env(name) {
  const value = process.env[name]
  return value && value.length > 0 ? value : undefined
}

function runtimeMode() {
  const value = env('KIVIO_PI_RUNTIME_MODE')
  return value === 'approval-required' || value === 'auto-accept-edits' || value === 'full-access'
    ? value
    : 'full-access'
}

function isInside(root, target) {
  return target.startsWith(root.endsWith(NodePath.sep) ? root : root + NodePath.sep) && target !== root
}

function resolveEditPath(input, cwd) {
  let target = input.replace(/[\u00A0\u2000-\u200A\u202F\u205F\u3000]/g, ' ')
  if (target.startsWith('@')) target = target.slice(1)
  if (target === '~') target = NodeOS.homedir()
  else if (target.startsWith('~/') || (process.platform === 'win32' && target.startsWith('~\\'))) {
    target = NodePath.join(NodeOS.homedir(), target.slice(2))
  }
  if (target.startsWith('file://')) target = NodeURL.fileURLToPath(target)
  if (target.length === 0 || target.includes('\0')) return undefined
  if (process.platform === 'win32') {
    if (target.startsWith('/') || target.startsWith('\\') || /^[a-z]:(?![\\/])/i.test(target)) return undefined
    const segments = target.replace(/^[a-z]:/i, '').split(/[\\/]/)
    if (
      segments.some(
        segment =>
          segment !== '.' &&
          segment !== '..' &&
          (/[. ]$/.test(segment) ||
            /[:<>"|?*]/.test(segment) ||
            /^(con|conin\$|conout\$|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³]) *(?:\.|$)/i.test(segment)),
      )
    ) {
      return undefined
    }
  }
  return NodePath.resolve(cwd, target)
}

async function isWorkspaceEdit(toolName, input, cwd) {
  if (
    typeof input !== 'object' ||
    input === null ||
    typeof input.path !== 'string' ||
    typeof cwd !== 'string' ||
    !NodePath.isAbsolute(cwd)
  ) {
    return false
  }
  try {
    const launchCwd = process.cwd()
    const root = await NodeFSP.realpath(launchCwd)
    if (cwd !== launchCwd && (await NodeFSP.realpath(cwd)) !== root) return false
    const target = resolveEditPath(input.path, cwd)
    if (target === undefined) return false
    let candidate = target
    for (;;) {
      const real = await NodeFSP.realpath(candidate).catch(error => {
        if (toolName === 'write' && error?.code === 'ENOENT') return undefined
        throw error
      })
      if (real !== undefined) {
        if (candidate === target) {
          if (!isInside(root, real)) return false
          const file = await NodeFSP.stat(real)
          return file.isFile() && file.nlink === 1
        }
        return (real === root || isInside(root, real)) && (await NodeFSP.stat(real)).isDirectory()
      }
      const exists = await NodeFSP.lstat(candidate).then(
        () => true,
        error => {
          if (error?.code === 'ENOENT') return false
          throw error
        },
      )
      const parent = NodePath.dirname(candidate)
      if (exists || parent === candidate) return false
      candidate = parent
    }
  } catch {
    return false
  }
}

function toolInputSummary(input) {
  let text
  try {
    text = JSON.stringify(input, null, 2) ?? String(input)
  } catch {
    text = String(input)
  }
  if (text.length <= 4_000) return text
  const hash = NodeCrypto.createHash('sha256').update(text, 'utf16le').digest('hex')
  return `${text.slice(0, 4_000)}\n... ${text.length - 4_000} more characters not shown (sha256 ${hash})`
}

function imageMimeType(data) {
  const bytes = Buffer.from(data.slice(0, 16), 'base64')
  const startsWith = (signature, offset = 0) => signature.every((byte, index) => bytes[offset + index] === byte)
  if (startsWith([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return 'image/png'
  if (startsWith([0xff, 0xd8, 0xff])) return 'image/jpeg'
  if (
    startsWith([0x47, 0x49, 0x46, 0x38, 0x37, 0x61]) ||
    startsWith([0x47, 0x49, 0x46, 0x38, 0x39, 0x61])
  ) {
    return 'image/gif'
  }
  if (startsWith([0x52, 0x49, 0x46, 0x46]) && startsWith([0x57, 0x45, 0x42, 0x50], 8)) return 'image/webp'
  return undefined
}

function normalizeParameters(schema) {
  return {
    ...schema,
    type: schema.type ?? 'object',
    ...(schema.properties === undefined ? { properties: {} } : {}),
  }
}

export default async function kivioMcpExtension(pi) {
  const shutdown = new AbortController()
  pi.on('session_shutdown', () => shutdown.abort())

  // Warn once when Pi RPC skips project-local .pi/ resources because the workspace is untrusted.
  let projectTrustChecked = false
  pi.on('before_agent_start', (_event, ctx) => {
    if (projectTrustChecked) return
    projectTrustChecked = true
    if (
      typeof ctx?.isProjectTrusted !== 'function' ||
      ctx.isProjectTrusted() ||
      process.argv.some(arg => arg === '--no-approve' || arg === '-na')
    ) {
      return
    }
    ctx.ui?.notify?.(
      `Pi 未加载当前目录（${ctx.cwd}）的项目级配置、扩展、Skill 与 MCP，因为该目录尚未受信任。可在终端中于该目录运行 pi 并执行 /trust，之后重新开始对话即可生效。`,
      'warning',
    )
  })

  // Relabel mismatched image MIME types from magic bytes so Anthropic does not permanently reject history.
  pi.on('context', event => {
    if (!Array.isArray(event?.messages)) return
    let changed = false
    const messages = event.messages.map(message => {
      const content = message?.content
      if (!Array.isArray(content)) return message
      let relabelled = false
      const next = content.map(block => {
        if (block?.type !== 'image' || typeof block.data !== 'string') return block
        const mimeType = imageMimeType(block.data)
        if (mimeType === undefined || mimeType === block.mimeType) return block
        relabelled = true
        return { ...block, mimeType }
      })
      if (!relabelled) return message
      changed = true
      return { ...message, content: next }
    })
    if (changed) return { messages }
  })

  // Service tier (e.g. Fast mode) + OpenRouter max_tokens guard.
  let serviceTier = env('KIVIO_PI_SERVICE_TIER')
  if (typeof pi.registerCommand === 'function') {
    pi.registerCommand('kivio-service-tier', {
      description: 'Set the service tier Kivio sends with provider requests',
      handler: async args => {
        const value = typeof args === 'string' ? args.trim() : ''
        serviceTier = value && value !== 'default' ? value : undefined
      },
    })
  }

  pi.on('before_provider_request', (event, ctx) => {
    const payload = event?.payload
    if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) return
    const replacement = { ...payload }
    let changed = false
    if (ctx?.model?.provider === 'openrouter') {
      for (const key of ['max_tokens', 'max_completion_tokens']) {
        const limit = replacement[key]
        if (typeof limit === 'number' && Number.isFinite(limit) && limit > 32_768) {
          replacement[key] = 32_768
          changed = true
        }
      }
    }
    const tiers = ctx?.model?.serviceTiers
    const advertised =
      serviceTier !== undefined && Array.isArray(tiers) && tiers.some(tier => tier?.id === serviceTier)
    if (serviceTier === 'fast' && ctx?.model?.api === 'anthropic-messages') {
      if (advertised || (tiers == null && ANTHROPIC_FAST_MODE_MODELS.has(ctx.model.id))) {
        replacement.speed = 'fast'
        changed = true
      }
    } else if (advertised) {
      replacement.service_tier = serviceTier
      changed = true
    }
    if (changed) return replacement
  })

  // Client-boundary permission enforcement for non-full-access modes.
  const registeredKivioTools = new Set()
  const hasBuiltinToolSearch = () =>
    typeof pi.getAllTools === 'function' &&
    pi.getAllTools().some(tool => tool.name === 'tool_search' && BUILTIN_TOOL_SEARCH_PATHS.has(tool.sourceInfo?.path ?? ''))
  const isBuiltinTool = name =>
    typeof pi.getAllTools === 'function' &&
    pi.getAllTools().some(
      tool =>
        tool.name === name &&
        tool.sourceInfo?.source === 'builtin' &&
        (tool.sourceInfo.path === `builtin:${name}` || tool.sourceInfo.path === `<builtin:${name}>`),
    )
  const isFirstPartyKivioTool = name => {
    if (!registeredKivioTools.has(name)) return false
    const extensionPath = env('KIVIO_PI_EXTENSION_PATH')
    if (!extensionPath || typeof pi.getAllTools !== 'function') return true
    return pi.getAllTools().some(
      tool =>
        tool.name === name &&
        typeof tool.sourceInfo?.path === 'string' &&
        NodePath.resolve(tool.sourceInfo.path) === NodePath.resolve(extensionPath),
    )
  }

  pi.on('tool_call', async (event, ctx) => {
    const mode = runtimeMode()
    if (mode === 'full-access') return
    const { toolName, input } = event
    // First-party Kivio-server MCP tools always auto-allow across permission tiers.
    if (isFirstPartyKivioTool(toolName)) return
    if (toolName === 'tool_search' && hasBuiltinToolSearch()) return
    if (READ_ONLY_TOOLS.has(toolName) && isBuiltinTool(toolName)) return
    if (
      mode === 'auto-accept-edits' &&
      FILE_CHANGE_TOOLS.has(toolName) &&
      isBuiltinTool(toolName) &&
      (await isWorkspaceEdit(toolName, input, ctx?.cwd))
    ) {
      return
    }
    const approved = await ctx.ui.confirm(
      `Allow ${toolName}?`,
      toolInputSummary(input),
      ctx?.signal ? { signal: ctx.signal } : {},
    )
    if (!approved) {
      return { block: true, reason: `${toolName} was declined in Kivio.` }
    }
  })

  const endpoint = env('KIVIO_MCP_URL')
  const authorization = env('KIVIO_MCP_AUTHORIZATION')
  if (!endpoint || !authorization) return

  const url = new URL(endpoint)
  if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || url.pathname !== '/mcp') {
    throw new Error('Kivio-server must use the local MCP endpoint')
  }

  let nextId = 1
  let sessionId
  let initialized
  const dynamicTools = typeof pi.getActiveTools === 'function' && typeof pi.setActiveTools === 'function'

  const post = async (message, signal) => {
    const response = await fetch(url, {
      method: 'POST', redirect: 'error', signal,
      headers: {
        Authorization: authorization, 'Content-Type': 'application/json',
        Accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': PROTOCOL,
        ...(sessionId ? { 'MCP-Session-Id': sessionId } : {}),
      },
      body: JSON.stringify({ jsonrpc: '2.0', ...message }),
    })
    sessionId = response.headers.get('mcp-session-id') || sessionId
    if (!response.ok) throw new Error(`Kivio-server ${message.method} failed (${response.status})`)
    if (message.id === undefined) { await response.body?.cancel(); return }
    let reply
    if (response.headers.get('content-type')?.startsWith('text/event-stream')) {
      const events = (await response.text()).split(/\r?\n\r?\n/).filter(Boolean).map(event =>
        JSON.parse(event.split(/\r?\n/).filter(line => line.startsWith('data:')).map(line => line.slice(5)).join('\n')))
      reply = events.find(event => event.id === message.id)
      if (dynamicTools && events.some(event => event.method === 'notifications/tools/list_changed')) {
        await loadTools(signal, true)
      }
    } else {
      reply = await response.json()
    }
    if (reply?.id !== message.id || reply.jsonrpc !== '2.0') throw new Error('Invalid Kivio-server response')
    if (reply.error) throw new Error(reply.error.message || 'Kivio-server request failed')
    return reply.result
  }

  const request = async (method, params, signal) => {
    const id = nextId++
    try {
      return await post({ id, method, params }, signal)
    } catch (error) {
      if (signal.aborted && !shutdown.signal.aborted) {
        await post({ method: 'notifications/cancelled', params: { requestId: id } }, AbortSignal.timeout(1000)).catch(() => {})
      }
      throw error
    }
  }

  const registered = new Set()
  async function loadTools(signal, activate = false) {
    const added = []
    const tools = []
    let cursor
    do {
      const catalog = await request('tools/list', cursor ? { cursor } : {}, signal)
      if (!Array.isArray(catalog?.tools)) throw new Error('Invalid Kivio-server tool catalog')
      tools.push(...catalog.tools)
      cursor = typeof catalog.nextCursor === 'string' && catalog.nextCursor.length > 0 ? catalog.nextCursor : undefined
    } while (cursor)

    for (const tool of tools) {
      if (typeof tool?.name !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(tool.name) || !tool.inputSchema || tool.inputSchema.type !== 'object') {
        throw new Error('Invalid Kivio-server chat tool')
      }
      if (registered.has(tool.name)) continue
      const publicName = `mcp__Kivio-server__${tool.name}`
      pi.registerTool({
        name: publicName, label: tool.name,
        description: tool.description || tool.name, parameters: normalizeParameters(tool.inputSchema),
        async execute(_id, args, signal) {
          const result = await request('tools/call', { name: tool.name, arguments: args ?? {} },
            AbortSignal.any([shutdown.signal, ...(signal ? [signal] : []), AbortSignal.timeout(630_000)]))
          if (dynamicTools && initialized?.capabilities?.tools?.listChanged && tool.name === 'tool_search'
            && Array.isArray(result?.structuredContent?.tools)
            && result.structuredContent.tools.some(found => !registered.has(found?.name))) {
            await loadTools(AbortSignal.any([shutdown.signal, AbortSignal.timeout(10_000)]), true)
          }
          if (!Array.isArray(result?.content)) throw new Error('Invalid Kivio-server tool result')
          const content = result.content.filter(part => part?.type === 'text' && typeof part.text === 'string'
            || part?.type === 'image' && typeof part.data === 'string' && typeof part.mimeType === 'string')
          if (content.length === 0 && result.structuredContent !== undefined) {
            content.push({ type: 'text', text: JSON.stringify(result.structuredContent) })
          }
          if (result.isError) {
            const errText = content.filter(part => part.type === 'text').map(part => part.text).join('\n')
            throw new Error(errText || `Kivio-server tool ${tool.name} failed`)
          }
          return { content, structuredContent: result.structuredContent, details: { server: 'Kivio-server', tool: tool.name } }
        },
      })
      registered.add(tool.name)
      registeredKivioTools.add(publicName)
      added.push(publicName)
    }
    if (activate && added.length) {
      const active = pi.getActiveTools()
      const missing = added.filter(name => !active.includes(name))
      if (missing.length) pi.setActiveTools([...active, ...missing])
    }
  }

  let startupPromise
  const ensureStarted = () => {
    if (startupPromise !== undefined) return startupPromise
    const attempt = (async () => {
      const startupSignal = AbortSignal.any([shutdown.signal, AbortSignal.timeout(10_000)])
      initialized = await request('initialize', {
        protocolVersion: PROTOCOL, capabilities: dynamicTools ? { experimental: { 'kivio.dynamicToolList': {} } } : {},
        clientInfo: { name: 'kivio-pi', version: '1.0.0' },
      }, startupSignal)
      if (initialized?.serverInfo?.name !== 'Kivio-server' || initialized.protocolVersion !== PROTOCOL) {
        throw new Error('Invalid Kivio-server initialization')
      }
      await post({ method: 'notifications/initialized' }, startupSignal)
      await loadTools(startupSignal)
    })()
    startupPromise = attempt
    attempt.catch(() => {
      if (startupPromise === attempt) startupPromise = undefined
    })
    return attempt
  }

  const initialStartup = ensureStarted()
  if (typeof pi.registerPendingNamespace === 'function') {
    pi.registerPendingNamespace('mcp__Kivio-server', initialStartup)
    await initialStartup.catch(() => undefined)
  } else {
    await initialStartup
  }

  pi.on('session_start', async (_event, ctx) => {
    try {
      await ensureStarted()
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error)
      ctx?.ui?.notify?.(`Kivio-server MCP 暂不可用：${message}`, 'warning')
    }
  })
}
