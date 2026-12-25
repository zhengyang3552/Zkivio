// Run after editing site assets. Cache keys depend only on the bytes served.
import { createHash } from 'node:crypto'
import { readFileSync, writeFileSync } from 'node:fs'

const root = new URL('../website/', import.meta.url)
const pages = ['index.html', 'privacy.html', 'plugins/index.html', 'docs/index.html']
const assets = /\b(href|src)="((?:\.{0,2}\/)?(?:styles\.css|market\.css|app\.js|market\.js|assets\/favicon\.(?:svg|png)))(?:\?v=[\da-f]+)?"/g

for (const file of pages) {
  const page = new URL(file, root)
  const html = readFileSync(page, 'utf8')
  const updated = html.replace(assets, (_, attr, path) => {
    const asset = path.startsWith('/') ? new URL(path.slice(1), root) : new URL(path, page)
    const digest = createHash('sha256').update(readFileSync(asset)).digest('hex').slice(0, 12)
    return attr + '="' + path + '?v=' + digest + '"'
  })
  if (updated !== html) writeFileSync(page, updated)
}
