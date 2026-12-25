import { expect, test } from '@playwright/test'

for (const cards of [false, true]) {
  test(`only cards retain a device column on hover and host handoff (cards: ${cards})`, async ({ page }) => {
    await page.setViewportSize({ width: 242, height: 420 })
    await page.goto('/scripts/fixtures/sidebar-devices.html' + (cards ? '?cards' : ''))
    const devices = page.locator('[role="img"][data-device-id]')
    const cliIcons = page.locator('img.agent-icon')
    await expect(cliIcons).toHaveCount(4)
    await expect(devices).toHaveCount(cards ? 6 : 0)
    const positions = () => devices.evaluateAll(nodes => nodes.map(node => {
      const { x, y, width, height } = node.getBoundingClientRect()
      return [node.getAttribute('aria-label'), x + width / 2, y + height / 2]
    }))
    for (const width of [242, 320]) {
      await page.setViewportSize({ width, height: 420 })
      await page.mouse.move(1, 400)
      const initial = await positions()
      if (cards) {
        expect(initial.map(([label]) => label)).toEqual(['MacBook', 'Windows', 'MacBook', 'Windows', 'MacBook', 'Windows'])
        expect(new Set(initial.map(([, x]) => x))).toEqual(new Set([width - 21]))
      } else {
        expect(initial).toEqual([])
      }
      const row = page.locator('.kv-conv-row[data-reorder-id]').first()
      await row.hover()
      await expect(row.locator('.kv-conv-actions')).toHaveCSS('opacity', '1')
      expect(await positions()).toEqual(initial)
      const actions = await row.locator('.kv-conv-actions').boundingBox()
      if (cards) expect(actions.x + actions.width).toBeLessThanOrEqual(initial[0][1] - 10)
      else expect(actions.x + actions.width).toBeGreaterThan(width - 20)
      for (const index of [-1, 1, 0]) {
        await page.evaluate(i => window.showDevice(i), index)
        await expect(page.locator('.kv-conv-row[data-reorder-id]')).toHaveCount(index < 0 ? 0 : 3)
        if (index !== -1) await expect(page.locator('.kv-conv-row[data-reorder-id]').first()).toContainText(index ? ' B' : ' A')
        await expect(cliIcons).toHaveCount(4)
        expect(await positions()).toEqual(initial)
      }
    }
  })
}
