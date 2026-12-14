// 通过 Chrome DevTools 协议操作模拟器里的 WebView：eval 一段 JS 或截图。
// 用法：node cdp.mjs eval "<expr>" | node cdp.mjs shot <out.png>
import fs from 'node:fs'

const [, , mode, arg] = process.argv
const targets = await (await fetch('http://127.0.0.1:9222/json')).json()
const target = targets.find((t) => t.type === 'page')
if (!target) throw new Error('no page target')
const ws = new WebSocket(target.webSocketDebuggerUrl)
await new Promise((resolve, reject) => {
  ws.addEventListener('open', resolve, { once: true })
  ws.addEventListener('error', reject, { once: true })
})

let seq = 0
const pending = new Map()
ws.addEventListener('message', (event) => {
  const message = JSON.parse(event.data)
  if (message.id && pending.has(message.id)) {
    pending.get(message.id)(message)
    pending.delete(message.id)
  }
})
const send = (method, params = {}) => new Promise((resolve) => {
  const id = ++seq
  pending.set(id, resolve)
  ws.send(JSON.stringify({ id, method, params }))
})

if (mode === 'eval') {
  const res = await send('Runtime.evaluate', {
    expression: arg,
    returnByValue: true,
    awaitPromise: true,
  })
  const payload = res.result?.result?.value ?? res.result?.exceptionDetails ?? res
  console.log(typeof payload === 'string' ? payload : JSON.stringify(payload, null, 2))
} else if (mode === 'metrics') {
  // metrics "WxH"：模拟视口（用于验证宽屏布局，不影响真机）
  const [w, h] = arg.split('x').map(Number)
  await send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 0, mobile: true })
  console.log('metrics set', w, h)
} else if (mode === 'wide') {
  // 单一 CDP 会话里：模拟宽屏 → 进设置页 → 量关键尺寸 → 截图
  const [w, h, shotPath] = arg.split('|')
  const W = Number(w), H = Number(h)
  await send('Emulation.setDeviceMetricsOverride', { width: W, height: H, deviceScaleFactor: 0, mobile: true })
  await send('Runtime.evaluate', { expression: "location.hash='#chat/settings'", returnByValue: true })
  await new Promise(r => setTimeout(r, 1500))
  const probe = await send('Runtime.evaluate', {
    expression: `(() => {
      const g = s => { const el = document.querySelector(s); if (!el) return null; const r = el.getBoundingClientRect(); return { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) }; };
      const btn = [...document.querySelectorAll('.kv-content .kv-btn')].map(b => Math.round(b.getBoundingClientRect().height));
      const pill = document.querySelector('.chat-titlebar-pill');
      return {
        w: innerWidth, h: innerHeight,
        compact: window.matchMedia('(max-width: 839px)').matches,
        nav: g('.settings-embedded-nav'), main: g('.settings-embedded-main'),
        navRowH: g('.settings-embedded-nav-item')?.h ?? null,
        btnHeights: [...new Set(btn)],
        pill: g('.chat-titlebar-pill'),
        pillBorder: pill ? getComputedStyle(pill).borderColor : null,
      };
    })()`,
    returnByValue: true,
  })
  console.log(JSON.stringify(probe.result?.result?.value ?? probe.result, null, 1))
  const shot = await send('Page.captureScreenshot', { format: 'png' })
  fs.writeFileSync(shotPath, Buffer.from(shot.result.data, 'base64'))
  console.log('saved', shotPath)
} else if (mode === 'shot') {
  const res = await send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false })
  fs.writeFileSync(arg, Buffer.from(res.result.data, 'base64'))
  console.log('saved', arg)
} else {
  throw new Error(`unknown mode ${mode}`)
}
ws.close()
