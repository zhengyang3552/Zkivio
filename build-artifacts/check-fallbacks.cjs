// 检查构建产物里剩余的 var(--text)/var(--accent) 纯色兜底（无 @supports 跟随的）
const fs = require('fs')
const files = fs.readdirSync('.').filter((x) => x.endsWith('.css'))
const main = files
  .map((f) => ({ f, s: fs.readFileSync(f, 'utf8') }))
  .sort((a, b) => b.s.length - a.s.length)[0]
const s = main.s
console.log('file:', main.f, 'size:', s.length)

// background:var(--text)} —— 其后不是 @supports 的（危险：白色色块）
const bgRe = /background:var\(--text\)\}(?!@supports \(color:color-mix)/g
let m
let n = 0
while ((m = bgRe.exec(s)) !== null && n < 5) {
  console.log('BG(no guard):', JSON.stringify(s.slice(Math.max(0, m.index - 90), m.index + 30)))
  n++
}
if (n === 0) console.log('BG(no guard): none')

const borderRe = /border-color:var\(--accent\)\}(?!@supports \(color:color-mix)/g
n = 0
while ((m = borderRe.exec(s)) !== null && n < 5) {
  console.log('BORDER(no guard):', JSON.stringify(s.slice(Math.max(0, m.index - 90), m.index + 30)))
  n++
}
if (n === 0) console.log('BORDER(no guard): none')
