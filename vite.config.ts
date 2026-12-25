/// <reference types="vitest" />
import fs from 'node:fs'
import path from 'node:path'
import eventSchema from './src/generated/chatProtocol.schema.json'
import syncSchema from './src/generated/chatSync.schema.json'
import Ajv2020 from 'ajv/dist/2020'
import standaloneCode from 'ajv/dist/standalone'
import { _ } from 'ajv/dist/compile/codegen'
import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'

/** Compile generated schemas in Node; the WebView CSP forbids runtime code generation. */
function chatProtocolValidators(): Plugin {
  const moduleId = 'virtual:chat-protocol-validators'
  const resolvedId = `\0${moduleId}`
  return {
    name: 'chat-protocol-validators',
    resolveId(id) { if (id === moduleId) return resolvedId },
    load(id) {
      if (id !== resolvedId) return
      const ajv = new Ajv2020({
        allErrors: false,
        strict: false,
        code: {
          source: true,
          esm: true,
          formats: _`({double: {type: 'number', validate: Number.isFinite}})`,
        },
        formats: {
          float: true, uint8: true, uint32: true, uint64: true, int64: true,
          double: { type: 'number', validate: Number.isFinite },
        },
      })
      ajv.addSchema(eventSchema, 'event')
      ajv.addSchema(syncSchema, 'sync')
      return standaloneCode(ajv, { validateEvent: 'event', validateSync: 'sync' })
    },
  }
}

/** Fail the build on static chunk import cycles; a cycle can run a chunk before its imports exist and blank the window. */
function chunkCycleGuard(): Plugin {
  return {
    name: 'chunk-cycle-guard',
    apply: 'build',
    generateBundle(_options, bundle) {
      const done = new Set<string>()
      const visit = (fileName: string, path: string[]) => {
        if (done.has(fileName)) return
        const start = path.indexOf(fileName)
        if (start !== -1) this.error(`Chunk import cycle: ${[...path.slice(start), fileName].join(' -> ')}`)
        const chunk = bundle[fileName]
        if (chunk?.type !== 'chunk') return
        for (const imported of chunk.imports) visit(imported, [...path, fileName])
        done.add(fileName)
      }
      for (const fileName of Object.keys(bundle)) visit(fileName, [])
    },
  }
}

/** Prevent WKWebView from pinning dev-only Vite prebundled deps in disk cache across rebuilds. */
function noImmutableDevDepsCache(): Plugin {
  return {
    name: 'no-immutable-dev-deps-cache',
    apply: 'serve',
    configureServer(server) {
      server.middlewares.use((request, response, next) => {
        if (request.url?.includes('/node_modules/.vite/deps/')) {
          const origSetHeader = response.setHeader.bind(response)
          response.setHeader = ((name: string, value: number | string | readonly string[]) => {
            if (name.toLowerCase() === 'cache-control') {
              return origSetHeader(name, 'no-store')
            }
            return origSetHeader(name, value)
          }) as typeof response.setHeader
        }
        next()
      })
    },
  }
}

/**
 * Streamdown ships a 60-byte circular dynamic re-export stub (`mermaid-*.js`) that
 * re-exports `Mermaid` back from its own already-loaded `chunk-*.js`. Left intact,
 * Rollup labels the entire shared markdown/chat chunk `mermaid-GHXKKRXX-*.js`,
 * creating a misleading second `mermaid*` chunk. Inline the self-reference so
 * `mermaid.core-*.js` is the sole Mermaid core chunk without altering runtime behavior.
 */
function inlineStreamdownMermaidStub(): Plugin {
  const dynamicImportRe = /import\((['"])(\.\/mermaid-[A-Za-z0-9_-]+\.js)\1\)/g
  return {
    name: 'inline-streamdown-mermaid-stub',
    apply: 'build',
    transform(code, id) {
      const normalized = id.replace(/\\/g, '/')
      if (!normalized.includes('/node_modules/streamdown/dist/') || !code.includes('./mermaid-')) {
        return null
      }
      const dir = path.dirname(id)
      const selfFile = path.basename(id)
      let changed = false
      const next = code.replace(dynamicImportRe, (match, _quote: string, relPath: string) => {
        const stubPath = path.resolve(dir, relPath)
        if (!fs.existsSync(stubPath)) return match
        const stubSource = fs.readFileSync(stubPath, 'utf8')
        const reExport = stubSource.match(/export\s*\{\s*([A-Za-z0-9_$]+)\s+as\s+Mermaid\s*\}\s*from\s*['"]\.\/([^'"]+)['"]/)
        if (!reExport || reExport[2] !== selfFile) return match
        changed = true
        return `Promise.resolve({Mermaid:${reExport[1]}})`
      })
      return changed ? { code: next, map: null } : null
    },
  }
}

// https://vitejs.dev/config/
export default defineConfig({
  base: './',
  resolve: {
    dedupe: ['katex', 'mermaid', 'react', 'react-dom'],
  },
  plugins: [chatProtocolValidators(), noImmutableDevDepsCache(), inlineStreamdownMermaidStub(), react(), chunkCycleGuard()],
  build: {
    target: 'esnext',
  },
  server: {
    // 参考源码会触发持续重载；构建产物和临时日志被占用时，监听会因 EBUSY 崩溃。
    // Rust 由 Tauri 负责重编译，避免 Vite 整页刷新时中断设备连接。
    watch: { ignored: ['**/src-tauri/src/**/*.rs', '**/task-GPUI/**', '**/target/**', '**/.scratch/**'] },
  },
  test: {
    // 路由底色回归需要真实 CSS；其余样式仍按默认跳过。
    css: { include: [/chat-01-main\.css/] },
    environment: 'node',
    environmentMatchGlobs: [
      ['src/**/*.test.tsx', 'jsdom'],
    ],
    include: ['src/**/*.{test,spec}.{ts,tsx}'],
    setupFiles: ['./src/test/setup.ts'],
  },
})
