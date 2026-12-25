/* global process */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import ts from 'typescript'
import {
  LEGACY_SHADCN_RAW_COLOR_FILES,
  LEGACY_SHADCN_RESTYLE_FILES,
} from '../eslint.config.mjs'

const CANONICAL_CONTROL_STYLE_OWNERS = new Set([
  'src/index.css',
  'src/styles/settings-02-pages.css',
  'src/styles/settings-controls.css',
  'src/styles/shared-surfaces.css',
  'src/styles/chat-01-main.css',
])

const LEGACY_KEYRING_MIGRATION_ALLOWLIST = new Set([
  'src-tauri/src/provider_oauth.rs',
])

const SQLITE_DIRECT_OPEN_ALLOWLIST = new Set([
  'crates/kivio-host-core/src/sqlite.rs',
  'crates/kivio-host-core/src/ownership.rs',
])

const SQLITE_DIRECT_OPEN_EXCLUDED_PREFIXES = [
  'crates/kivio-link-server/',
]

const PROGRESS_RING_DURATION_ALLOWLIST = new Set([
  'src/chat/ContextIndicator.tsx',
  'src/chat/ExternalCliAccount.tsx',
  'src/chat/dock/WorkspaceUsageSection.tsx',
])

const SHARED_CONTROL_CLASS_RE = /\.(kv-(?:btn|icon-btn|input|textarea|select|toggle|checkbox))(?![A-Za-z0-9_-])/
const SKIN_PROPERTY_RE = /^\s*(height|min-height|max-height|padding(?:-(?:top|right|bottom|left|inline|block))?|background(?:-color)?|color|border(?:-(?:color|width|radius|top|right|bottom|left))?|font-size|box-shadow|outline)\s*:/m

const COMMIT_HEADER_RE = /^(?:Merge |Revert "|(?:feat|fix|refactor|perf|test|docs|build|ci|chore|style|revert)(?:\([a-z0-9_./-]+\))?!?: .+)/
const BANNED_COMMIT_MIMICRY_RE = /\b(?:modeled on|modelled on|align(?:ed)? with|like t3|port(?:ed)? from|copied from)\b|(?:参考|对齐|模仿|移植)\s*(?:了\s*)?(?:T3|OMP|oh-my-pi|ZCode|OpenCode|Claude Desktop|Cursor)/i

function walkFiles(dir, predicate) {
  if (!fs.existsSync(dir)) return []
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) return walkFiles(full, predicate)
    return predicate(entry.name, full) ? [full] : []
  })
}

function relPath(root, file) {
  return path.relative(root, file).replaceAll('\\', '/')
}

function stripBlockComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, ' '))
}

function stripJsComments(text) {
  return stripBlockComments(text).replace(/(^|[^:\\])\/\/.*$/gm, '$1')
}

export function checkCssInvariants(root) {
  const violations = []
  const cssFiles = ['src']
    .flatMap((dir) => walkFiles(path.join(root, dir), (name) => name.endsWith('.css')))

  for (const file of cssFiles) {
    const rel = relPath(root, file)
    const stripped = stripBlockComments(fs.readFileSync(file, 'utf8'))

    // 1. Standard scrollbar-width / scrollbar-color disables ::-webkit-scrollbar capsule styling.
    for (const match of stripped.matchAll(/\bscrollbar-(?:width|color)\s*:/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'css_scrollbar_override',
        file: rel,
        line,
        detail: 'Do not declare scrollbar-width or scrollbar-color; use .custom-scrollbar instead.',
      })
    }

    // 2. Shared controls own height, padding, colors, borders, radius, focus, and typography.
    if (!CANONICAL_CONTROL_STYLE_OWNERS.has(rel)) {
      const ruleRe = /([^{}]+)\{([^{}]*)\}/g
      for (const match of stripped.matchAll(ruleRe)) {
        const selectorGroup = match[1].trim()
        const body = match[2]
        const selectors = selectorGroup.split(',').map((s) => s.trim())
        const targetsControl = selectors.some((sel) => {
          if (!SHARED_CONTROL_CLASS_RE.test(sel)) return false
          // Child element selectors like `.kv-icon-btn > svg` are descendant selectors, not control skin.
          const after = sel.split(SHARED_CONTROL_CLASS_RE).pop() ?? ''
          return !/^\s*[>+~\s]\s*[a-zA-Z]/.test(after)
        })
        if (targetsControl && SKIN_PROPERTY_RE.test(body)) {
          const line = stripped.slice(0, match.index).split('\n').length
          violations.push({
            kind: 'css_shared_control_restyle',
            file: rel,
            line,
            detail: `Page CSS must not override shared control visual skin (${selectorGroup.replace(/\s+/g, ' ')}).`,
          })
        }
      }
    }
  }
  return violations
}

export function checkTsMotionAndScrollbarInvariants(root) {
  const violations = []
  const tsFiles = ['src'].flatMap((dir) =>
    walkFiles(
      path.join(root, dir),
      (name) => /\.[cm]?tsx?$/.test(name) && !/\.(?:test|spec)\.[cm]?tsx?$/.test(name),
    ),
  )

  for (const file of tsFiles) {
    const rel = relPath(root, file)
    const stripped = stripJsComments(fs.readFileSync(file, 'utf8'))

    for (const match of stripped.matchAll(/\bscrollbar(?:Width|Color)\s*:/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'inline_scrollbar_override',
        file: rel,
        line,
        detail: 'Do not set inline scrollbarWidth/scrollbarColor; use .custom-scrollbar.',
      })
    }

    for (const match of stripped.matchAll(/(?:^|[\s"'`])transition-all(?=[\s"'`]|$)/gm)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'motion_transition_all',
        file: rel,
        line,
        detail: 'Avoid transition-all; specify transitioned properties and use --kv-dur-* / --kv-ease-* tokens.',
      })
    }

    if (!PROGRESS_RING_DURATION_ALLOWLIST.has(rel)) {
      for (const match of stripped.matchAll(/(?:^|[\s"'`])duration-\d+(?=[\s"'`]|$)/gm)) {
        const line = stripped.slice(0, match.index).split('\n').length
        violations.push({
          kind: 'motion_hardcoded_duration',
          file: rel,
          line,
          detail: 'Avoid hardcoded Tailwind duration-<N>; use duration-[var(--kv-dur-fast|normal|slow)].',
        })
      }
    }
  }
  return violations
}

const MANAGED_STATE_STRUCTS = [
  { file: 'src-tauri/src/state.rs', structName: 'AppState' },
  { file: 'src-tauri/src/bots/mod.rs', structName: 'Bots' },
  { file: 'crates/kivio-work/src/bots/mod.rs', structName: 'Bots' },
  { file: 'src-tauri/src/im/mod.rs', structName: 'ImGateway' },
  { file: 'crates/kivio-im/src/lib.rs', structName: 'ImGateway' },
  { file: 'src-tauri/src/remote_web/mod.rs', structName: 'RemoteWebGateway' },
  { file: 'crates/kivio-remote/src/remote_web/mod.rs', structName: 'RemoteWebGateway' },
  { file: 'src-tauri/src/scheduled_tasks/mod.rs', structName: 'ScheduledTasks' },
  { file: 'crates/kivio-work/src/scheduled_tasks/mod.rs', structName: 'ScheduledTasks' },
]

export function checkAppStateEncapsulation(root) {
  const violations = []
  for (const { file, structName } of MANAGED_STATE_STRUCTS) {
    const statePath = path.join(root, file)
    if (!fs.existsSync(statePath)) continue
    const source = fs.readFileSync(statePath, 'utf8')
    const marker = `pub struct ${structName} {`
    const structBody = source.split(marker)[1]?.split('\n}')[0] ?? ''
    for (const rawLine of structBody.split('\n')) {
      const line = rawLine.trim()
      if (!line || line.startsWith('//') || line.startsWith('#')) continue
      if (line.startsWith('pub ') || line.startsWith('pub(')) {
        for (const forbidden of ['Mutex<', 'RwLock<', 'Atomic', 'HashMap<', 'BTreeMap<', 'HashSet<', 'BTreeSet<']) {
          if (line.includes(forbidden)) {
            violations.push({
              kind: 'app_state_public_primitive',
              file,
              line: 1,
              detail: `${structName} must encapsulate domain locks and maps behind owner handles: ${line}`,
            })
          }
        }
      }
    }
  }
  return violations
}

export function checkLegacyLintCeilings(root) {
  const violations = []
  if (LEGACY_SHADCN_RESTYLE_FILES.length > 53) {
    violations.push({
      kind: 'legacy_restyle_ceiling_exceeded',
      file: 'eslint.config.mjs',
      line: 1,
      detail: `LEGACY_SHADCN_RESTYLE_FILES grew to ${LEGACY_SHADCN_RESTYLE_FILES.length} (max 53). Fix new files instead of allowlisting.`,
    })
  }
  if (LEGACY_SHADCN_RAW_COLOR_FILES.length > 42) {
    violations.push({
      kind: 'legacy_raw_color_ceiling_exceeded',
      file: 'eslint.config.mjs',
      line: 1,
      detail: `LEGACY_SHADCN_RAW_COLOR_FILES grew to ${LEGACY_SHADCN_RAW_COLOR_FILES.length} (max 42). Use semantic theme tokens instead of allowlisting.`,
    })
  }
  for (const rel of [...new Set([...LEGACY_SHADCN_RESTYLE_FILES, ...LEGACY_SHADCN_RAW_COLOR_FILES])]) {
    if (!fs.existsSync(path.join(root, rel))) {
      violations.push({
        kind: 'stale_legacy_lint_entry',
        file: 'eslint.config.mjs',
        line: 1,
        detail: `Remove deleted file from ESLint legacy list: ${rel}`,
      })
    }
  }
  return violations
}

const DEFAULT_MARKDOWN_LINK_DOCS = [
  'AGENTS.md',
  'README.md',
  'README.en.md',
  'CONTEXT.md',
  'PRODUCT.md',
  'docs/ARCHITECTURE.md',
  'docs/architecture-state-ownership.md',
  'docs/backup.md',
  'docs/engineering-standards.md',
  'docs/im-channels.md',
  'docs/RELEASE_PACKAGING.md',
]

export function checkMarkdownLinks(root, docRelPaths = DEFAULT_MARKDOWN_LINK_DOCS) {
  const violations = []
  const linkRe = /\[[^\]]*\]\(([^)#\s]+)(?:#[^)]*)?\)/g
  for (const rel of docRelPaths) {
    const full = path.join(root, rel)
    if (!fs.existsSync(full)) continue
    const raw = fs.readFileSync(full, 'utf8').replace(/```[\s\S]*?```/g, '')
    for (const match of raw.matchAll(linkRe)) {
      const target = match[1]
      if (/^(?:https?:|mailto:|file:|conversation:)/i.test(target)) continue
      const resolved = path.resolve(path.dirname(full), target)
      if (!fs.existsSync(resolved)) {
        const line = raw.slice(0, match.index).split('\n').length
        violations.push({
          kind: 'broken_markdown_link',
          file: rel,
          line,
          detail: `Broken relative link target: ${target}`,
        })
      }
    }
  }
  return violations
}

export function validateCommitMessage(message) {
  const trimmed = message.trim()
  const [header = ''] = trimmed.split(/\r?\n/, 1)
  const violations = []
  if (!COMMIT_HEADER_RE.test(header)) {
    violations.push('Commit subject must follow `type(scope): summary` (e.g. `feat(chat): ...` or `fix(agent): ...`).')
  }
  if (BANNED_COMMIT_MIMICRY_RE.test(trimmed)) {
    violations.push('Commit message must describe Kivio behavior directly without external-project mimicry phrases (e.g. "modeled on T3", "align with OMP", "参考/对齐/模仿 ...").')
  }
  return violations
}

export function checkNoNewKeyringUsage(root) {
  const violations = []
  const rsFiles = [
    ...walkFiles(path.join(root, 'src-tauri/src'), (name) => name.endsWith('.rs')),
    ...walkFiles(path.join(root, 'crates'), (name) => name.endsWith('.rs')),
  ]
  for (const file of rsFiles) {
    const rel = relPath(root, file)
    if (LEGACY_KEYRING_MIGRATION_ALLOWLIST.has(rel)) continue
    const stripped = stripJsComments(fs.readFileSync(file, 'utf8'))
    for (const match of stripped.matchAll(/\b(?:use\s+keyring\b|keyring::)/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'os_keyring_forbidden',
        file: rel,
        line,
        detail: 'OS Keychain / `keyring` crate is strictly forbidden; store credentials in app_data_dir() private JSON files (0700 dir / 0600 file).',
      })
    }
  }
  return violations
}

function isRustIdentChar(ch) {
  return ch !== undefined && /[A-Za-z0-9_]/.test(ch)
}

function blankSpanPreservingNewlines(chars, source, from, to) {
  for (let k = from; k < to; k++) {
    chars[k] = source[k] === '\n' ? '\n' : ' '
  }
}

function maskRustCommentsAndLiterals(source) {
  const n = source.length
  const out = new Array(n)
  let i = 0

  while (i < n) {
    const ch = source[i]
    const next = source[i + 1]

    if (ch === '/' && next === '/') {
      const start = i
      i += 2
      while (i < n && source[i] !== '\n') i++
      blankSpanPreservingNewlines(out, source, start, i)
      continue
    }

    if (ch === '/' && next === '*') {
      const start = i
      i += 2
      let depth = 1
      while (i < n && depth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') {
          depth++
          i += 2
        } else if (source[i] === '*' && source[i + 1] === '/') {
          depth--
          i += 2
        } else {
          i++
        }
      }
      blankSpanPreservingNewlines(out, source, start, i)
      continue
    }

    if (
      (ch === 'r' || ((ch === 'b' || ch === 'c') && next === 'r')) &&
      !isRustIdentChar(source[i - 1])
    ) {
      const prefixLen = ch === 'r' ? 1 : 2
      let j = i + prefixLen
      let hashes = 0
      while (j < n && source[j] === '#') {
        hashes++
        j++
      }
      if (j < n && source[j] === '"') {
        const start = i
        j++
        while (j < n) {
          if (source[j] === '"') {
            let k = 0
            while (k < hashes && source[j + 1 + k] === '#') k++
            if (k === hashes) {
              j += 1 + hashes
              break
            }
          }
          j++
        }
        blankSpanPreservingNewlines(out, source, start, j)
        i = j
        continue
      }
    }

    if (ch === '"') {
      const start = i
      i++
      while (i < n) {
        if (source[i] === '\\') {
          i += 2
          continue
        }
        if (source[i] === '"') {
          i++
          break
        }
        i++
      }
      blankSpanPreservingNewlines(out, source, start, i)
      continue
    }

    if (ch === "'") {
      if (next === '\\') {
        const start = i
        i += 2
        if (i < n) i++
        while (i < n && source[i] !== "'" && source[i] !== '\n') i++
        if (i < n && source[i] === "'") i++
        blankSpanPreservingNewlines(out, source, start, i)
        continue
      }
      if (i + 1 < n && next !== '\n' && next !== "'") {
        const cp = source.codePointAt(i + 1)
        const step = cp !== undefined && cp > 0xffff ? 2 : 1
        if (source[i + 1 + step] === "'") {
          const end = i + 2 + step
          blankSpanPreservingNewlines(out, source, i, end)
          i = end
          continue
        }
      }
    }

    out[i] = ch
    i++
  }

  return out.join('')
}

function skipWs(s, pos) {
  while (pos < s.length && /\s/.test(s[pos])) pos++
  return pos
}

function findMatchingDelimiter(s, openIdx, openCh, closeCh) {
  let depth = 0
  for (let i = openIdx; i < s.length; i++) {
    if (s[i] === openCh) depth++
    else if (s[i] === closeCh) {
      depth--
      if (depth === 0) return i + 1
    }
  }
  return s.length
}

function splitTopLevelCommas(expr) {
  const parts = []
  let depth = 0
  let start = 0
  for (let i = 0; i < expr.length; i++) {
    if (expr[i] === '(') depth++
    else if (expr[i] === ')') depth--
    else if (expr[i] === ',' && depth === 0) {
      parts.push(expr.slice(start, i))
      start = i + 1
    }
  }
  parts.push(expr.slice(start))
  return parts
}

function isTestOnlyPredicate(expr) {
  const trimmed = expr.trim()
  if (trimmed === 'test') return true
  const allMatch = /^all\s*\(([\s\S]*)\)$/.exec(trimmed)
  if (!allMatch) return false
  return splitTopLevelCommas(allMatch[1]).some((part) => isTestOnlyPredicate(part))
}

function isTestOnlyCfgAttr(attrBody) {
  const match = /^cfg\s*\(([\s\S]*)\)$/.exec(attrBody.trim())
  return match ? isTestOnlyPredicate(match[1]) : false
}

function readRustIdent(s, pos) {
  if (pos >= s.length || !/[A-Za-z_]/.test(s[pos])) return null
  let end = pos + 1
  while (end < s.length && /[A-Za-z0-9_]/.test(s[end])) end++
  return { ident: s.slice(pos, end), end }
}

const RUST_SEMICOLON_ITEMS = new Set(['use', 'type', 'static', 'let'])
const RUST_BRACE_OR_SEMICOLON_ITEMS = new Set([
  'mod', 'fn', 'struct', 'enum', 'union', 'trait', 'impl', 'extern', 'macro_rules',
])
const RUST_ITEM_MODIFIERS = new Set(['default', 'async', 'unsafe'])

function classifyRustAnnotatedItem(s, start) {
  let pos = skipWs(s, start)
  while (pos < s.length) {
    const tok = readRustIdent(s, pos)
    if (!tok) return 'other'
    const { ident, end } = tok
    if (ident === 'pub') {
      pos = skipWs(s, end)
      if (s[pos] === '(') pos = findMatchingDelimiter(s, pos, '(', ')')
      pos = skipWs(s, pos)
      continue
    }
    if (RUST_ITEM_MODIFIERS.has(ident)) {
      pos = skipWs(s, end)
      continue
    }
    if (ident === 'const') {
      const nextPos = skipWs(s, end)
      const nextTok = readRustIdent(s, nextPos)
      if (nextTok && (nextTok.ident === 'fn' || nextTok.ident === 'unsafe' || nextTok.ident === 'extern')) {
        pos = nextPos
        continue
      }
      return 'semicolon'
    }
    if (RUST_SEMICOLON_ITEMS.has(ident)) return 'semicolon'
    if (RUST_BRACE_OR_SEMICOLON_ITEMS.has(ident)) return 'item'
    return 'other'
  }
  return 'other'
}

function findRustAnnotatedItemEnd(s, start) {
  let pos = skipWs(s, start)
  while (pos < s.length && s[pos] === '#') {
    const bracketPos = skipWs(s, pos + 1)
    if (s[bracketPos] === '[') {
      pos = skipWs(s, findMatchingDelimiter(s, bracketPos, '[', ']'))
      continue
    }
    break
  }

  const kind = classifyRustAnnotatedItem(s, pos)
  let paren = 0
  let bracket = 0
  let brace = 0

  while (pos < s.length) {
    const ch = s[pos]
    if (paren === 0 && bracket === 0 && brace === 0) {
      if (kind === 'semicolon') {
        if (ch === ';') return pos + 1
      } else if (kind === 'item') {
        if (ch === ';') return pos + 1
        if (ch === '{') return findMatchingDelimiter(s, pos, '{', '}')
      } else {
        if (ch === ';') return pos + 1
        if (ch === ',') return pos + 1
        if (ch === '}') return pos
        if (ch === ':' && s[pos + 1] === ':' && s[pos + 2] === '<') {
          pos = findMatchingDelimiter(s, pos + 2, '<', '>')
          continue
        }
        if (ch === '{') {
          const afterBrace = findMatchingDelimiter(s, pos, '{', '}')
          const peek = skipWs(s, afterBrace)
          if (s[peek] === '=' && s[peek + 1] === '>') {
            pos = peek + 2
            continue
          }
          return s[peek] === ',' ? peek + 1 : afterBrace
        }
      }
    }

    if (ch === '(') paren++
    else if (ch === ')' && paren > 0) paren--
    else if (ch === '[') bracket++
    else if (ch === ']' && bracket > 0) bracket--
    else if (ch === '{') brace++
    else if (ch === '}') {
      if (brace === 0) return pos
      brace--
    }
    pos++
  }

  return s.length
}

export function stripRustCfgTest(source) {
  const masked = maskRustCommentsAndLiterals(source)
  const chars = [...masked]
  const n = masked.length
  let i = 0
  let braceDepth = 0

  while (i < n) {
    const ch = masked[i]
    if (ch === '{') {
      braceDepth++
      i++
      continue
    }
    if (ch === '}') {
      if (braceDepth > 0) braceDepth--
      i++
      continue
    }
    if (ch === '#') {
      const next = skipWs(masked, i + 1)
      if (masked[next] === '!') {
        const bracketPos = skipWs(masked, next + 1)
        if (masked[bracketPos] === '[') {
          const afterAttr = findMatchingDelimiter(masked, bracketPos, '[', ']')
          const attrBody = masked.slice(bracketPos + 1, afterAttr - 1)
          if (isTestOnlyCfgAttr(attrBody)) {
            if (braceDepth === 0) {
              blankSpanPreservingNewlines(chars, masked, i, n)
              break
            }
            let end = afterAttr
            let inner = 0
            while (end < n) {
              if (masked[end] === '{') inner++
              else if (masked[end] === '}') {
                if (inner === 0) break
                inner--
              }
              end++
            }
            blankSpanPreservingNewlines(chars, masked, i, end)
            i = end
            continue
          }
        }
      } else if (masked[next] === '[') {
        const afterAttr = findMatchingDelimiter(masked, next, '[', ']')
        const attrBody = masked.slice(next + 1, afterAttr - 1)
        if (isTestOnlyCfgAttr(attrBody)) {
          const end = findRustAnnotatedItemEnd(masked, afterAttr)
          blankSpanPreservingNewlines(chars, masked, i, end)
          i = end
          continue
        }
      }
    }
    i++
  }

  return chars.join('')
}

export function checkSqliteOpenCentralized(root) {
  const violations = []
  const rsFiles = [
    ...walkFiles(path.join(root, 'src-tauri/src'), (name) => name.endsWith('.rs')),
    ...walkFiles(path.join(root, 'crates'), (name) => name.endsWith('.rs')),
  ]
  for (const file of rsFiles) {
    const rel = relPath(root, file)
    const segments = rel.split('/')
    const baseName = segments[segments.length - 1]
    if (segments.includes('target') || segments.includes('tests')) continue
    if (/(^|_)tests\.rs$/.test(baseName)) continue
    if (SQLITE_DIRECT_OPEN_ALLOWLIST.has(rel)) continue
    if (SQLITE_DIRECT_OPEN_EXCLUDED_PREFIXES.some((prefix) => rel.startsWith(prefix))) continue

    const prodOnly = stripRustCfgTest(fs.readFileSync(file, 'utf8'))
    for (const match of prodOnly.matchAll(/\bConnection::open(?:_with_flags(?:_and_vfs)?)?\s*\(/g)) {
      const line = prodOnly.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'sqlite_direct_open_forbidden',
        file: rel,
        line,
        detail: 'Use kivio_host_core::sqlite helpers instead of bare Connection::open / Connection::open_with_flags / Connection::open_with_flags_and_vfs in production code.',
      })
    }
  }
  return violations
}

// CLI adapters own transport and native sessions. Chat commits a turn once.
export function checkChatExecutionOwnership(root) {
  const violations = []
  const adapterDirs = [
    path.join(root, 'src-tauri/src/external_agents'),
    path.join(root, 'crates/kivio-external-agents/src'),
  ]
  for (const adapters of adapterDirs) {
    for (const file of walkFiles(adapters, (name) => name.endsWith('.rs') && !/(^|_)tests\.rs$/.test(name))) {
      const source = stripJsComments(fs.readFileSync(file, 'utf8'))
      for (const match of source.matchAll(/\b(?:ChatReplyGuard|RegisteredRunGuard|register_reply_run|finish_reply_generation|push_assistant_message|finish_run|register_run)\b/g)) {
        violations.push({
          kind: 'chat_turn_ownership',
          file: relPath(root, file),
          line: source.slice(0, match.index).split('\n').length,
          detail: `Move ${match[0]} into Chat. Return the CLI result through the Chat execution entry point.`,
        })
      }
    }
  }
  return violations
}

const IPC_SCOPE_EXCLUDED_FILES = new Set([
  'src/api/environmentIpc.ts',
  'src/api/remoteBridge.ts',
  'src/api/activeEnvironmentBridge.ts',
])

// Commands registered as SessionBasic in policy.rs so Remote Web sessions can query them,
// but intentionally pinned to invokeLocalHost on Desktop because they inspect or update
// the local desktop host itself (local Remote Web server, OS fonts, Desktop updater).
const IPC_LOCAL_HOST_SESSION_BASIC_ALLOWLIST = new Set([
  'remote_web_snapshot',
  'list_system_fonts',
  'check_github_latest_release',
])

export function extractScopedPolicyCommands(policySource) {
  const stripped = stripJsComments(policySource)
  const scoped = new Set()
  const helperRe = /\b(?:session_basic|session_basic_full_scope|session_basic_receipt_required|owner_full_device)\s*\(\s*"([^"]+)"/g
  for (const match of stripped.matchAll(helperRe)) {
    scoped.add(match[1])
  }
  const rawPolicyRe = /\bpolicy\s*\(\s*"([^"]+)"\s*,\s*CommandTier::(?:SessionBasic|OwnerFullDevice)\b/g
  for (const match of stripped.matchAll(rawPolicyRe)) {
    scoped.add(match[1])
  }
  return scoped
}

/**
 * Any command registered as SessionBasic or OwnerFullDevice in policy.rs is environment-scoped
 * and must be called via `invokeEntity` / `entityInvokeFor`, never bare `invoke` or `invokeLocalHost`.
 */
export function checkIpcEnvironmentScoping(root) {
  const policyPath = path.join(root, 'crates/kivio-remote/src/remote_web/policy.rs')
  if (!fs.existsSync(policyPath)) return []
  const scopedCommands = extractScopedPolicyCommands(fs.readFileSync(policyPath, 'utf8'))
  if (scopedCommands.size === 0) return []

  const candidates = [
    ...walkFiles(
      path.join(root, 'src/api'),
      (name) => /\.[cm]?tsx?$/.test(name) && !/\.(?:test|spec)\.[cm]?tsx?$/.test(name),
    ),
    ...(fs.existsSync(path.join(root, 'src/chat/api.ts')) ? [path.join(root, 'src/chat/api.ts')] : []),
  ]

  const violations = []
  for (const file of candidates) {
    const rel = relPath(root, file)
    if (IPC_SCOPE_EXCLUDED_FILES.has(rel)) continue
    const content = fs.readFileSync(file, 'utf8')
    const sourceFile = ts.createSourceFile(file, content, ts.ScriptTarget.Latest, true)
    const bareInvokeLocals = new Set()
    const ipcNamespaces = new Set()

    const collectImports = (node) => {
      if (ts.isImportDeclaration(node) && node.importClause?.namedBindings) {
        const specifier = ts.isStringLiteral(node.moduleSpecifier) ? node.moduleSpecifier.text : ''
        const isIpcModule = specifier === '@tauri-apps/api/core' || /(?:^|\/)environmentIpc$/.test(specifier)
        if (ts.isNamedImports(node.importClause.namedBindings)) {
          for (const element of node.importClause.namedBindings.elements) {
            const exportedName = (element.propertyName ?? element.name).text
            if (exportedName === 'invoke' || exportedName === 'invokeLocalHost') {
              bareInvokeLocals.add(element.name.text)
            }
          }
        } else if (isIpcModule && ts.isNamespaceImport(node.importClause.namedBindings)) {
          ipcNamespaces.add(node.importClause.namedBindings.name.text)
        }
      }
      ts.forEachChild(node, collectImports)
    }
    collectImports(sourceFile)

    if (bareInvokeLocals.size === 0 && ipcNamespaces.size === 0) continue

    const inspectCalls = (node) => {
      if (ts.isCallExpression(node) && node.arguments.length >= 1) {
        let callee = null
        if (ts.isIdentifier(node.expression) && bareInvokeLocals.has(node.expression.text)) {
          callee = node.expression.text
        } else if (
          ts.isPropertyAccessExpression(node.expression)
          && ts.isIdentifier(node.expression.expression)
          && ipcNamespaces.has(node.expression.expression.text)
          && (node.expression.name.text === 'invoke' || node.expression.name.text === 'invokeLocalHost')
        ) {
          callee = `${node.expression.expression.text}.${node.expression.name.text}`
        }

        if (callee) {
          const arg0 = node.arguments[0]
          if (ts.isStringLiteral(arg0) || ts.isNoSubstitutionTemplateLiteral(arg0)) {
            const command = arg0.text
            if (scopedCommands.has(command) && !IPC_LOCAL_HOST_SESSION_BASIC_ALLOWLIST.has(command)) {
              const line = sourceFile.getLineAndCharacterOfPosition(node.getStart(sourceFile)).line + 1
              violations.push({
                kind: 'ipc_unscoped_entity_command',
                file: rel,
                line,
                detail: `Command "${command}" is SessionBasic/OwnerFullDevice in policy.rs and must use invokeEntity/entityInvokeFor instead of ${callee}().`,
              })
            }
          }
        }
      }
      ts.forEachChild(node, inspectCalls)
    }
    inspectCalls(sourceFile)
  }

  return violations
}

export function collectEngineeringViolations(root) {
  return [
    ...checkCssInvariants(root),
    ...checkTsMotionAndScrollbarInvariants(root),
    ...checkAppStateEncapsulation(root),
    ...checkChatExecutionOwnership(root),
    ...checkNoNewKeyringUsage(root),
    ...checkSqliteOpenCentralized(root),
    ...checkIpcEnvironmentScoping(root),
    ...checkLegacyLintCeilings(root),
    ...checkMarkdownLinks(root),
  ]
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
  const commitMsgFlag = process.argv.indexOf('--commit-msg')
  if (commitMsgFlag !== -1) {
    const msgArg = process.argv[commitMsgFlag + 1] ?? ''
    const msg = fs.existsSync(msgArg) ? fs.readFileSync(msgArg, 'utf8') : msgArg
    const issues = validateCommitMessage(msg)
    if (issues.length > 0) {
      for (const issue of issues) console.error(`Commit message violation: ${issue}`)
      process.exit(1)
    }
    console.log('Commit message check passed.')
    process.exit(0)
  }

  const violations = collectEngineeringViolations(root)
  if (violations.length > 0) {
    console.error('Engineering invariant violations:')
    for (const v of violations) {
      console.error(`  [${v.kind}] ${v.file}:${v.line} — ${v.detail}`)
    }
    process.exit(1)
  }
  console.log('Engineering invariants passed (CSS controls, scrollbars, motion tokens, AppState encapsulation, Chat turn ownership, no OS keyring, centralized SQLite opens, IPC environment scoping, doc links).')
}
