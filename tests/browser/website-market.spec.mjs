import { expect, test } from '@playwright/test'
import { fileURLToPath } from 'node:url'

const site = fileURLToPath(new URL('../../website/', import.meta.url))
const lightScheme = /^(?:light|only light|light only)$/
const base = {
  id: 'github', name: 'GitHub', channel: 'official', version: '1.1.0', minHostVersion: '4.0.7',
  icon: '/plugin-market/v1/icons/' + 'a'.repeat(64) + '.svg', categoryIds: ['developer-tools'],
  summary: '检查仓库的拉取请求', inputHint: '检查构建', components: ['skills'], dependencies: [],
  author: 'Kivio', bundled: 'bundled/github', repository: 'github/github-mcp-server',
  history: ['1.1.0', '1.0.0'].map((version, i) => ({
    version, publishedAt: '2026-12-10T01:02:03Z', commit: String(i).repeat(40), sequence: 2 - i,
  })),
}
const data = {
  commit: base.history[0].commit,
  categories: [{ id: 'developer-tools', name: '开发者工具' }, { id: 'cloud', name: '云服务' }],
  plugins: [base, {
    ...base, id: 'demo', name: 'Demo', categoryIds: ['cloud'], channel: 'community',
    summary: '<img src=x onerror=alert(1)>', repository: 'https://example.com',
  }],
}

test.use({ locale: 'zh-CN', reducedMotion: 'reduce' })

test.beforeEach(async ({ page }) => {
  // Serve the exact static assets without Vite rewriting the root-relative links.
  await page.route('**/*', route => {
    const { pathname } = new URL(route.request().url())
    if (pathname === '/plugin-market/v1/catalog.json') return route.fulfill({ json: data })
    if (pathname === base.icon) return route.fulfill({ path: site + 'assets/kivio-mark.svg' })
    if (['/', '/docs/', '/plugins/'].includes(pathname)) return route.fulfill({ path: site + pathname.slice(1) + 'index.html' })
    if (/^\/(?:privacy\.html|app\.js|plugins\/(?:market\.js|market\.css|en\.js)|styles\.css|assets\/[\w-]+\.(?:svg|png))$/.test(pathname)) {
      return route.fulfill({ path: site + pathname.slice(1) })
    }
    return route.abort()
  })
})

test('first visits use light surfaces even on a dark system', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  for (const [path, selector] of [
    ['/', '.hero'], ['/privacy.html', 'body'], ['/plugins/', '.plugin'], ['/docs/', 'body'],
  ]) {
    await page.goto(path)
    await expect(page.locator('html')).toHaveCSS('color-scheme', lightScheme)
    const surface = page.locator(selector).first()
    await expect(surface).toBeVisible()
    await expectLightSurface(surface)
    if (path === '/plugins/') {
      await surface.hover()
      await expectLightSurface(surface)
      await surface.click()
      await expectLightSurface(page.getByRole('dialog'))
    }
  }
})

async function expectLightSurface(surface) {
  // A light native control scheme alone still permits dark card styles.
  const background = await surface.evaluate(el => getComputedStyle(el).backgroundColor)
  const rgb = background.match(/\d+/g).slice(0, 3).map(Number)
  expect(Math.min(...rgb), background).toBeGreaterThan(190)
}

test('Chromium automatic darkening keeps the actual pixels light', async ({ browserName, context, page }) => {
  test.skip(browserName !== 'chromium', 'Automatic darkening is a Chromium CDP feature')
  const cdp = await context.newCDPSession(page)
  await cdp.send('Emulation.setAutoDarkModeOverride', { enabled: true })
  // Auto Dark can invert the final frame even when getComputedStyle returns warm white.
  // Decode the left gutter pixel in a separate page without the rendering override.
  const reader = await context.newPage()
  for (const path of ['/', '/privacy.html', '/plugins/', '/docs/']) {
    await page.goto(path)
    const png = await page.screenshot({ clip: { x: 8, y: 96, width: 1, height: 1 } })
    const rgb = await reader.evaluate(async bytes => {
      const image = await createImageBitmap(new Blob([new Uint8Array(bytes)], { type: 'image/png' }))
      const canvas = new OffscreenCanvas(1, 1).getContext('2d')
      canvas.drawImage(image, 0, 0)
      image.close()
      return Array.from(canvas.getImageData(0, 0, 1, 1).data).slice(0, 3)
    }, [...png])
    expect(Math.min(...rgb), path + ' RGB ' + rgb.join(',')).toBeGreaterThan(190)
  }
})

test('a cached copy of the old unversioned theme cannot darken the new site', async ({ page }) => {
  const assets = ['/styles.css', '/plugins/market.css', '/app.js']
  const loaded = new Set()
  // Model the old responses explicitly because Playwright routing disables HTTP caching.
  await page.route(url => assets.includes(url.pathname), route => {
    const { pathname, searchParams } = new URL(route.request().url())
    if (/^[a-f0-9]{12}$/.test(searchParams.get('v'))) {
      loaded.add(pathname)
      return route.fallback()
    }
    if (pathname === '/app.js') {
      return route.fulfill({ contentType: 'text/javascript', body: 'document.body.style.backgroundColor = "#070709"' })
    }
    return route.fulfill({ contentType: 'text/css', body: 'body, .hero, .plugin { background: #070709 !important }' })
  })
  for (const path of ['/', '/privacy.html', '/plugins/']) {
    await page.goto(path)
    await expectLightSurface(page.locator('body'))
  }
  await expectLightSurface(page.locator('.plugin').first())
  expect(loaded).toEqual(new Set(assets))
})

test('docs remember explicit night reading independently of system preferences', async ({ page }) => {
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.goto('/docs/')
  const toggle = page.locator('#docsThemeToggle')
  await expect(toggle).toHaveText('夜读')
  await toggle.click()
  await expect(page.locator('html')).toHaveCSS('color-scheme', 'dark')
  await page.emulateMedia({ colorScheme: 'light' })
  await page.reload()
  await expect(page.locator('html')).toHaveCSS('color-scheme', 'dark')
  await toggle.click()
  await page.reload()
  await expect(page.locator('html')).toHaveCSS('color-scheme', lightScheme)
})

test('market filters, shares and restores a result without installing', async ({ page }) => {
  await page.goto('/plugins/')
  const entries = page.locator('.plugin')
  await expect(entries).toHaveCount(2)
  await page.getByText('开发者工具', { exact: true }).click()
  await expect(entries).toHaveCount(1)
  await page.keyboard.press('/')
  await expect(page.locator('#search')).toBeFocused()
  await page.locator('#search').fill('github 仓库')
  await entries.click()
  await expect(page).toHaveURL(/\/plugins\/\?plugin=github$/)
  await expect(page.locator('dialog .release')).toHaveCount(2)
  await expect(page.locator('dialog .btn-pill')).toHaveAttribute('href', 'kivio://plugins/github')
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog')).toBeHidden()
  await expect(page.locator('#search')).toHaveValue('github 仓库')
  await expect(entries).toHaveCount(1)
  await page.goForward()
  await expect(page.getByRole('dialog')).toBeVisible()
  await page.reload()
  await page.locator('#dismiss').click()
  await expect(entries).toHaveCount(1)
  await page.getByText('清除筛选').click()
  await page.locator('#source').selectOption('community')
  await expect(entries).toHaveCount(1)
  await entries.click()
  await expect(page.locator('#content p').first()).toHaveText(data.plugins[1].summary)
  await expect(page.locator('#content p img, #content a[href*="example.com"]')).toHaveCount(0)
})

test('direct links handle removal and retry a failed fetch', async ({ page }) => {
  await page.route('**/catalog.json', route => route.fulfill({ status: 503 }), { times: 1 })
  await page.goto('/plugins/?plugin=missing')
  await page.locator('#retry').click()
  await expect(page.getByRole('dialog')).toContainText('找不到这个插件')
  await expect(page.locator('a[href^="kivio:"]')).toHaveCount(0)
  await page.locator('#dismiss').click()
  await expect(page).toHaveURL(/\/plugins\/$/)
  await page.locator('#language').click()
  await expect(page.locator('h1')).toContainText('Plugin marketplace')
  await page.locator('#search').fill('absent')
  await expect(page.locator('#message')).toContainText('No matching plugins')
})

test('narrow screens keep content and dialog actions in the viewport', async ({ page }) => {
  for (const width of [320, 390, 768, 1360]) {
    await page.setViewportSize({ width, height: 720 })
    await page.goto('/plugins/?plugin=github')
    await expect(page.locator('#plugin-title')).toHaveText('GitHub')
    for (const selector of ['.topbar-inner', '.search-box', 'dialog', '#content', '.filters']) {
      expect(await page.locator(selector).evaluate(el => el.scrollWidth <= el.clientWidth + 1), selector).toBe(true)
    }
    await expect(page.locator('#dismiss')).toBeInViewport()
  }
})
