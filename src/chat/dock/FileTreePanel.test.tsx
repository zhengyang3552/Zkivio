import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { FileTreePanel } from './FileTreePanel'
import { selectEnvironmentView } from '../../api/environmentView'
import { dockApi } from './api'

vi.mock('./api', () => {
  const entries = ['README.md', 'App.tsx', 'package.json'].map(path => ({ path, kind: 'file', hidden: false }))
  return { dockApi: {
    fsList: (_workdir: string, path: string) => Promise.resolve({ entries: path ? [] : [{ path: 'src', kind: 'dir', hidden: false }, ...entries], hasMore: false }),
    fsSearch: vi.fn(() => Promise.resolve({ entries, truncated: false })),
  } }
})
vi.mock('./workspaceActivity', () => ({ workspaceActivity: { isAvailable: () => true, subscribe: () => () => {} } }))

it('distinguishes denied access from an empty or temporarily unreachable remote directory', async () => {
  selectEnvironmentView('win', false, {})
  const read = vi.spyOn(dockApi, 'fsList').mockRejectedValueOnce(Object.assign(new Error('forbidden'), { status: 403 }))
  const view = render(<FileTreePanel workdir="C:/private" active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
  try {
    expect(await screen.findByText(/当前设备未开放此目录/)).toBeVisible()
    expect(screen.queryByText('此目录为空')).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: '刷新' }))
    expect(await screen.findByText('README.md')).toBeVisible()
  } finally {
    view.unmount()
    read.mockRestore()
    selectEnvironmentView('', true)
  }
})

it('restores the file tree offset only for the same connection and directory', async () => {
  const mac = {}
  const open = async (session: object, workdir: string) => {
    selectEnvironmentView('mac', true, session)
    const view = render(<FileTreePanel workdir={workdir} active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
    const scroller = (await screen.findByText('README.md')).closest('.overflow-y-auto')!
    return { scroller, unmount: view.unmount }
  }
  try {
    const first = await open(mac, '/one')
    first.scroller.scrollTop = 48
    first.unmount()
    const second = await open(mac, '/two')
    expect(second.scroller.scrollTop).toBe(0)
    second.unmount()
    const back = await open(mac, '/one')
    expect(back.scroller.scrollTop).toBe(48)
    back.unmount()
    const replaced = await open({}, '/one')
    expect(replaced.scroller.scrollTop).toBe(0)
    replaced.unmount()
  } finally {
    selectEnvironmentView('', true)
  }
})

describe('file tree icons', () => {
  it('updates folder artwork when the directory is expanded', async () => {
    const props = { workdir: '/project', active: true, lang: 'zh' as const, onExpandedChange: () => {} }
    const { rerender } = render(<FileTreePanel {...props} expandedPaths={[]} />)
    const row = (await screen.findByText('src')).closest('[role="button"]')!
    const folder = row.querySelector('svg')!
    expect(folder.querySelector('use')).toHaveAttribute('href', '#file-tree-icon-chevron')
    expect(row.querySelector('.lucide-folder')).toBeNull()
    expect(folder).toHaveAttribute('height', '16')
    expect(folder).toHaveStyle({ transform: 'rotate(-90deg)' })
    rerender(<FileTreePanel {...props} expandedPaths={['src']} />)
    expect(row.querySelector('svg')).not.toHaveStyle({ transform: 'rotate(-90deg)' })
  })

  it.each([false, true])('uses Pierre icons in tree and search rows (search: %s)', async searching => {
    render(<FileTreePanel workdir="/project" active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
    await screen.findByText('README.md')
    if (searching) {
      fireEvent.change(screen.getByRole('textbox'), { target: { value: 'read' } })
      await waitFor(() => expect(dockApi.fsSearch).toHaveBeenCalled())
    }
    for (const [name, token] of [['README.md', 'markdown'], ['App.tsx', 'react'], ['package.json', 'json']]) {
      const row = screen.getByText(name).closest('[role="button"]')
      expect(row?.querySelector('use')).toHaveAttribute('href', `#file-tree-builtin-${token}`)
    }
  })

  it('编辑行出错时行高可自然增长，不再被固定行高裁掉', async () => {
    render(<FileTreePanel workdir="/project" active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
    await screen.findByText('README.md')
    fireEvent.click(screen.getByRole('button', { name: '新建文件' }))
    const input = await screen.findByPlaceholderText('输入名称…')
    fireEvent.change(input, { target: { value: 'a/b' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(await screen.findByText('名称不能包含路径分隔符')).toBeInTheDocument()

    // 编辑行外层：minHeight 保留 ROW_HEIGHT，但不再写死 height，让错误文案把行撑高。
    const virtualRow = input.closest('[data-index]') as HTMLElement
    const rowBox = virtualRow.firstElementChild as HTMLElement
    expect(rowBox.style.height).toBe('')
    expect(rowBox.style.minHeight).not.toBe('')
    // 虚拟行本身也不再写死高度（measure 模式由 react-virtual 测量）。
    expect(virtualRow.style.height).toBe('')
  })
})

it('distinguishes directory resolution and retry from a confirmed empty folder', async () => {
  const props = { workdir: '', active: true, lang: 'zh' as const, expandedPaths: [], onExpandedChange: vi.fn(), retryDirectory: vi.fn() }
  const { rerender } = render(<FileTreePanel {...props} directoryStatus="locating" />)
  expect(screen.getByText('正在定位工作目录…')).toBeVisible()
  expect(screen.queryByText('此目录为空')).toBeNull()
  expect(screen.getByRole('button', { name: '新建文件' })).toBeDisabled()
  rerender(<FileTreePanel {...props} directoryStatus="failed" />)
  fireEvent.click(screen.getByRole('button', { name: /无法定位工作目录/ }))
  expect(props.retryDirectory).toHaveBeenCalledOnce()
  const list = vi.spyOn(dockApi, 'fsList').mockResolvedValueOnce({ entries: [], hasMore: false })
  try {
    rerender(<FileTreePanel {...props} directoryStatus="ready" workdir="C:/test" />)
    expect(await screen.findByText('此目录为空')).toBeVisible()
  } finally {
    list.mockRestore()
  }
})
