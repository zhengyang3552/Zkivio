import { expect, test } from '@playwright/test'

test.beforeEach(async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
})

for (const [name, actions] of [
  ['展开分支对话', '.kv-conv-actions'],
  ['展开子话题', '.kv-bot-row-actions'],
]) {
  test(`${name} stays clickable at its original position when actions appear`, async ({ page }) => {
    await page.goto('/scripts/fixtures/sidebar-actions.html')
    const toggle = page.getByRole('button', { name })
    const buttons = page.locator(actions).first()
    for (const width of [200, 320]) {
      await page.setViewportSize({ width, height: 420 })
      await page.mouse.move(1, 400)
      await expect(page.locator('#root')).toHaveCSS('width', `${width}px`)
      await expect(buttons).toHaveCSS('opacity', '0')
      await expect(toggle).toBeVisible()
      const before = await toggle.boundingBox()
      const x = before.x + before.width / 2
      const y = before.y + before.height / 2
      await page.mouse.move(x, y)
      await expect(buttons).toHaveCSS('opacity', '1')
      expect(await toggle.boundingBox()).toEqual(before)
      await page.mouse.click(x, y)
      const expanded = page.getByRole('button', { name: name.replace('展开', '收起') })
      await expect(expanded).toHaveAttribute('aria-expanded', 'true')
      await expanded.click()
    }
    await page.mouse.move(1, 400)
    await expect(buttons).toHaveCSS('opacity', '0')
    const beforeFocus = await toggle.boundingBox()
    await page.keyboard.press('Shift+Tab')
    await expect(buttons).toHaveCSS('opacity', '1')
    expect(await toggle.boundingBox()).toEqual(beforeFocus)
  })
}

test('Bot item count remains a click target while the menu actions are visible', async ({ page }) => {
  await page.setViewportSize({ width: 200, height: 420 })
  await page.goto('/scripts/fixtures/sidebar-actions.html?needsYou')
  const badge = page.getByTitle('有事项等待你拍板')
  await expect(badge).toBeVisible()
  const before = await badge.boundingBox()
  await page.mouse.move(before.x + before.width / 2, before.y + before.height / 2)
  await expect(page.locator('.kv-bot-row-actions')).toHaveCSS('opacity', '1')
  expect(await badge.boundingBox()).toEqual(before)
  await page.mouse.down()
  await page.mouse.up()
  await expect.poll(() => page.evaluate(() => window.openedTab)).toBe('bot_items')
})
