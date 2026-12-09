import { useState } from 'react'
import { fireEvent, screen, within } from '@testing-library/react'
import { render } from '../../test/renderWithNotices'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'
import { ThemeTab } from './ThemeTab'
import { makeSettings } from './testFixtures'
import { BUILTIN_THEMES } from '../../theme/theme'
import type { ThemeDefinition } from '../../theme/types'
import type { Settings } from '../../api/tauri'
import { isMac, isWindows } from '../../chat/platform'

function Harness({ failFirst = false, settings: initial }: { failFirst?: boolean; settings?: Partial<Settings> }) {
  const [settings, setSettings] = useState(() => makeSettings(initial))
  const [draft, setDraft] = useState<ThemeDefinition | null>(null)
  const [failed, setFailed] = useState(false)
  return <ThemeTab settings={settings} lang="zh" draft={draft} onDraftChange={setDraft}
    onCommit={async (update: (current: Settings) => Settings) => {
      if (failFirst && !failed) { setFailed(true); throw new Error('Disk unavailable') }
      setSettings(current => update(current))
    }} />
}

describe('ThemeTab', () => {
  it('retains the edited palette after a failed save and lets the user retry', async () => {
    const user = userEvent.setup()
    render(<Harness failFirst />)
    await user.click(screen.getByRole('button', { name: '复制为自定义主题' }))
    const name = screen.getByRole('textbox', { name: '主题名称' })
    await user.clear(name)
    await user.type(name, 'My theme')
    const color = screen.getByRole('textbox', { name: 'light.surface' })
    await user.clear(color)
    await user.type(color, '#abcdef')
    await user.click(screen.getByRole('button', { name: '保存主题' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Disk unavailable')
    expect(screen.getByRole('textbox', { name: 'light.surface' })).toHaveValue('#abcdef')
    await user.click(screen.getByRole('button', { name: '保存主题' }))
    expect(await screen.findByRole('radio', { name: /My theme/ })).toBeEnabled()
    expect(screen.queryByRole('textbox', { name: '主题名称' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '应用主题' }))
    expect(await screen.findByRole('radio', { name: /My theme/ })).toHaveTextContent('正在使用')
    expect(BUILTIN_THEMES[0].light.surface).not.toBe('#abcdef')
  })

  it('rejects invalid colors without replacing the draft or allowing save', async () => {
    const user = userEvent.setup()
    render(<Harness />)
    await user.click(screen.getByRole('button', { name: '复制为自定义主题' }))
    const color = screen.getByRole('textbox', { name: 'light.surface' })
    await user.clear(color)
    await user.type(color, '#bad')
    expect(screen.getByRole('button', { name: '保存主题' })).toBeDisabled()
    expect(color).toHaveAttribute('aria-invalid', 'true')
    await user.click(screen.getByRole('button', { name: '取消编辑' }))
    expect(screen.queryByRole('textbox', { name: 'light.surface' })).not.toBeInTheDocument()
    expect(screen.getByRole('radio', { name: /中性/ })).toBeEnabled()
  })

  it('lets keyboard selection preview a theme without changing the active theme', async () => {
    const user = userEvent.setup()
    render(<Harness />)
    screen.getByRole('radio', { name: /中性/ }).focus()
    await user.keyboard('{ArrowRight}')
    expect(screen.getByRole('radio', { name: /暖白/ })).toHaveFocus()
    expect(screen.getByRole('radio', { name: /暖白/ })).toBeChecked()
    expect(screen.getByRole('radio', { name: /中性/ })).toHaveTextContent('正在使用')
    expect(screen.getByRole('button', { name: '应用主题' })).toBeEnabled()
    await user.keyboard('{End}{ArrowRight}')
    expect(screen.getByRole('radio', { name: /中性/ })).toHaveFocus()
    expect(screen.getByRole('radio', { name: /中性/ })).toBeChecked()
  })

  it('synchronizes the picker and hex input, retaining invalid colors across palette switches', async () => {
    const user = userEvent.setup()
    render(<Harness />)
    await user.click(screen.getByRole('button', { name: '复制为自定义主题' }))
    fireEvent.change(screen.getByLabelText('light.surface.picker'), { target: { value: '#123456' } })
    expect(screen.getByRole('textbox', { name: 'light.surface' })).toHaveValue('#123456')
    const modes = within(screen.getByRole('group', { name: '编辑色板' }))
    await user.click(modes.getByRole('button', { name: '深色' }))
    const dark = screen.getByRole('textbox', { name: 'dark.surface' })
    await user.clear(dark)
    await user.type(dark, '#bad')
    await user.click(modes.getByRole('button', { name: '浅色' }))
    expect(screen.getByRole('textbox', { name: 'light.surface' })).toHaveValue('#123456')
    expect(screen.getByRole('button', { name: '保存主题' })).toBeDisabled()
    expect(screen.getByRole('alert')).toHaveTextContent('另一套色板')
    await user.click(modes.getByRole('button', { name: /深色/ }))
    expect(screen.getByRole('textbox', { name: 'dark.surface' })).toHaveValue('#bad')
  })

  it('模板在背景里，一套配置同时管背景和侧栏', async () => {
    const user = userEvent.setup()
    render(<Harness settings={{ backgroundImage: 'bg-data-url', sidebarMode: 'translucent' }} />)
    // 模板行始终在（属于背景），半透明只露「底色不透明度」。
    expect(screen.getByRole('button', { name: '效果模板' })).toHaveTextContent('半透明')
    expect(screen.getByText('底色不透明度')).toBeInTheDocument()
    expect(screen.queryByText('模糊程度')).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '效果模板' }))
    await user.click(screen.getByRole('option', { name: '模糊' }))
    // 模糊：浓度仍是同一个滑块，另加一个背景图半径。
    expect(await screen.findByText('模糊程度')).toBeInTheDocument()
    expect(screen.getAllByText('模糊程度')).toHaveLength(1)
    expect(screen.getByText('底色不透明度')).toBeInTheDocument()

    // 亚克力只铺薄底，浓度同样听滑块（不再写死 72%）——只在 Windows / macOS 的选项表里出现。
    if (isMac || isWindows) {
      await user.click(screen.getByRole('button', { name: '效果模板' }))
      await user.click(screen.getByRole('option', { name: '亚克力' }))
      expect(screen.getByText('底色不透明度')).toBeInTheDocument()
      expect(screen.queryByText('模糊程度')).not.toBeInTheDocument()
    }
  })

  it('自定义模板才展开背景 / 侧栏两个面板', async () => {
    const user = userEvent.setup()
    render(<Harness settings={{ backgroundImage: 'bg-data-url', sidebarTransparent: true, sidebarMode: 'custom' }} />)
    const titles = Array.from(document.querySelectorAll('.sidebar-custom-title')).map(node => node.textContent)
    expect(titles).toEqual(['背景', '侧栏'])
    // 两个面板各有浓度 + 模糊，一共两组。
    expect(screen.getAllByText('底色不透明度')).toHaveLength(2)
    expect(screen.getAllByText('模糊程度')).toHaveLength(2)

    await user.click(screen.getByRole('button', { name: '效果模板' }))
    await user.click(screen.getByRole('option', { name: '透明' }))
    expect(screen.queryAllByText('底色不透明度')).toHaveLength(0)
    expect(screen.queryAllByText('模糊程度')).toHaveLength(0)
  })

  it('侧栏开关只决定侧栏跟不跟背景，不影响模板本身', async () => {
    const user = userEvent.setup()
    render(<Harness settings={{ backgroundImage: 'bg-data-url', sidebarTransparent: true, sidebarMode: 'blur' }} />)
    expect(screen.getByRole('button', { name: '效果模板' })).toHaveTextContent('模糊')

    await user.click(screen.getByRole('switch', { name: '侧边栏透明' }))
    // 模板与滑块都还在，只是侧栏不再跟着透。
    expect(screen.getByRole('button', { name: '效果模板' })).toHaveTextContent('模糊')
    expect(screen.getByText('模糊程度')).toBeInTheDocument()
  })

  it('Linux 上没背景图时开关直接禁用（窗口不透明，透不出东西）', () => {
    render(<Harness settings={{ sidebarTransparent: false, sidebarMode: 'translucent' }} />)
    const toggle = screen.getByRole('switch', { name: '侧边栏透明' })
    if (isMac || isWindows) {
      expect(toggle).toBeEnabled()
    } else {
      expect(toggle).toBeDisabled()
      expect(screen.getByText(/先设一张背景图/)).toBeInTheDocument()
    }
  })
})
