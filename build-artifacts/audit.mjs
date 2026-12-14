// 逐页 UI 审计：透明文字 / 横向溢出 / 白色色块 / 页面级横向滚动
// 用法：node audit.mjs            → 审计全部页面
//       node audit.mjs shot       → 审计并逐页截图
import fs from 'node:fs'

const [, , mode] = process.argv
const takeShots = mode === 'shot'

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
const send = (method, params = {}) =>
  new Promise((resolve) => {
    const id = ++seq
    pending.set(id, resolve)
    ws.send(JSON.stringify({ id, method, params }))
  })
const evalJs = async (expr) => {
  const r = await send('Runtime.evaluate', { expression: expr, returnByValue: true })
  return r.result?.result?.value
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const shot = async (name) => {
  const r = await send('Page.captureScreenshot', { format: 'png' })
  fs.writeFileSync(`shots/audit-${name}.png`, Buffer.from(r.result.data, 'base64'))
}

// 审计片段：在当前页面执行，返回问题清单
const AUDIT = `(() => {
  const out = { transparentText: [], whiteSlab: [], overflowX: [], pageOverflow: 0 };
  out.pageOverflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
  const vw = document.documentElement.clientWidth;
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT);
  let node;
  const seen = new Set();
  while ((node = walker.nextNode())) {
    if (seen.has(node)) continue;
    const r = node.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) continue;
    const cs = getComputedStyle(node);
    const isDark = document.documentElement.classList.contains('dark');
    // 1) 可见文字被透明
    if (node.children.length === 0 && node.textContent.trim().length > 2 && cs.color === 'rgba(0, 0, 0, 0)') {
      out.transparentText.push(node.textContent.trim().slice(0, 24));
      continue;
    }
    // 2) 深色主题下的大块白色/近白背景（面积 > 400px²）
    const m = cs.backgroundColor.match(/rgba?\\((\\d+), (\\d+), (\\d+)(?:, ([\\d.]+))?\\)/);
    if (isDark && m) {
      const [rr, gg, bb] = [Number(m[1]), Number(m[2]), Number(m[3])];
      const alpha = m[4] === undefined ? 1 : Number(m[4]);
      if (alpha > 0.9 && rr > 235 && gg > 235 && bb > 235 && r.width * r.height > 400) {
        const key = node.className?.toString?.().slice(0, 60) || node.tagName;
        if (!seen.has(key)) { out.whiteSlab.push(key); seen.add(key); }
      }
    }
    // 3) 元素横向溢出可视区（右侧超出 > 8px，且宽 > 60px）；
    //    完全离屏的元素（left >= vw）是关闭态的抽屉/Dock，属于正常裁剪，跳过。
    if (r.right > vw + 8 && r.width > 60 && r.left < vw) {
      const key = node.className?.toString?.().slice(0, 60) || node.tagName;
      if (!seen.has('o' + key)) { out.overflowX.push(key + ' right=' + Math.round(r.right)); seen.add('o' + key); }
    }
  }
  out.transparentText = [...new Set(out.transparentText)].slice(0, 5);
  out.whiteSlab = out.whiteSlab.slice(0, 5);
  out.overflowX = out.overflowX.slice(0, 5);
  return out;
})()`

const routeList = process.argv.slice(2).length
  ? process.argv.slice(2)
  : [
      '#chat',
      '#chat/plugins',
      '#chat/tasks',
      '#chat/works',
      '#chat/extensions',
      '#chat/settings',
    ]

await evalJs("location.hash='#chat'")
await sleep(1500)

const report = []
for (const route of routeList) {
  await evalJs(`location.hash=${JSON.stringify(route)}`)
  await sleep(1500)
  if (route === '#chat/settings') {
    const navTexts = await evalJs(
      `JSON.stringify([...document.querySelectorAll('.settings-embedded-nav-item')].map(b=>b.innerText.trim()))`,
    )
    let navs = []
    try { navs = JSON.parse(navTexts) } catch {}
    for (const nav of navs) {
      await evalJs(
        `(() => { const b=[...document.querySelectorAll('.settings-embedded-nav-item')].find(x=>x.innerText.trim()===${JSON.stringify(nav)}); b?.click(); return 'ok' })()`,
      )
      await sleep(1300)
      const res = await evalJs(AUDIT)
      if (takeShots) await shot(route.slice(6) + '-' + nav)
      report.push({ page: `设置/${nav}`, ...res })
    }
  } else {
    const res = await evalJs(AUDIT)
    if (takeShots) await shot(route.slice(6))
    report.push({ page: route, ...res })
  }
}

const bad = report.filter(
  (r) => r.transparentText.length || r.whiteSlab.length || r.overflowX.length || r.pageOverflow > 0,
)
console.log('== 有问题的页面 ==')
console.log(JSON.stringify(bad.length ? bad : '无', null, 1))
