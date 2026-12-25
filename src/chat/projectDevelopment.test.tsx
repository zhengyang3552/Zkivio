import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { environmentView, selectEnvironmentView } from '../api/environmentView'
import { useComposerDraft } from './hooks/useComposerDraft'
import { desktopProjectModels, withHostProjectModel, emptyProjectDevelopment, saveProjectDevelopment, useProjectDevelopment } from './projectDevelopment'
import { ProjectDevelopmentDialog } from './ProjectDevelopmentDialog'
import { ProjectToolbar } from './dock/ProjectToolbar'
import { useProjectRepositories } from './dock/useProjectRepositories'
import { dockApi } from './dock/api'

vi.mock('./dock/api', () => ({ dockApi: { projectRepositories: vi.fn() } }))
vi.mock('./dock/useGitBadge', () => ({ useGitBadge: () => ({ state: { status: 'ready' } }) }))
vi.mock('./dock/useDockCapabilities', () => ({
  isEmbeddedDock: () => true, useDockCapabilities: () => ({ gitWrite: true, terminal: true }),
}))
vi.mock('../api/settingsCache', () => ({ getSettingsCached: async () => ({ chatTools: {} }) }))
vi.mock('./scheduledTasks/ScheduledRuntimeFields', () => ({ ScheduledRuntimeFields: () => null }))

afterEach(() => {
  act(() => selectEnvironmentView('', true))
  window.localStorage.clear()
})

describe('project development preferences', () => {
  it('publishes only model settings from the host and never mixes client scripts or other devices', () => {
    selectEnvironmentView('mac', true)
    const other = emptyProjectDevelopment('elsewhere')
    other.target.agentRuntime = { kind: 'chat' }
    saveProjectDevelopment(environmentView(), other)
    selectEnvironmentView('win', true)
    const win = emptyProjectDevelopment('shared')
    win.target = { ...win.target, agentRuntime: { kind: 'builtin' }, model: 'win-model', providerId: 'win-provider', thinkingLevel: 'high' }
    win.actions.start = 'private-command'
    win.previewUrl = 'http://localhost:9876'
    saveProjectDevelopment(environmentView(), win)
    const models = desktopProjectModels(environmentView())
    expect(models).toEqual({ shared: {
      agentRuntime: { kind: 'builtin' }, model: 'win-model', providerId: 'win-provider', thinkingLevel: 'high',
    } })
    selectEnvironmentView('win')
    const local = emptyProjectDevelopment('shared')
    local.target.agentRuntime = { kind: 'external', externalAgentId: 'mac-cli' }
    const project = withHostProjectModel('shared', local, models.shared)
    expect(project?.target).toEqual(win.target)
    expect(project?.actions.start).toBe('')
    expect(project?.previewUrl).toBe('')
    expect(desktopProjectModels(environmentView())).toEqual({})
  })

  it('scopes draft defaults to the device and project, preserving explicit picks and the base model', () => {
    selectEnvironmentView('studio')
    const prefs = emptyProjectDevelopment('shop')
    prefs.target.agentRuntime = { kind: 'external', externalAgentId: 'codex', externalSandbox: 'workspace-write' }
    prefs.target.model = 'project-model'
    prefs.target.providerId = 'project-provider'
    prefs.worktree = true
    saveProjectDevelopment(environmentView(), prefs)

    const { result, rerender } = renderHook((id: string) => {
      const project = useProjectDevelopment(id)
      return useComposerDraft({ model: 'global', providerId: 'p', agentRuntime: { kind: 'builtin' }, thinkingLevel: null }, project)
    }, { initialProps: 'shop' })
    expect(result.current.value).toMatchObject({ agentRuntime: prefs.target.agentRuntime, worktree: true })
    act(() => result.current.setModel('late-default'))
    expect(result.current.value.model).toBe('project-model')
    act(() => result.current.setWorktree(false))
    expect(result.current.value.worktree).toBe(false)
    act(() => result.current.resetProject())
    expect(result.current.value.worktree).toBe(true)
    rerender('other')
    expect(result.current.value).toMatchObject({ agentRuntime: { kind: 'builtin' }, model: 'late-default', worktree: false })
    rerender('shop')
    expect(result.current.value.worktree).toBe(true)
    const oldOwner = environmentView()
    act(() => selectEnvironmentView('laptop'))
    expect(result.current.value).toMatchObject({ agentRuntime: { kind: 'builtin' }, worktree: false })
    expect(() => saveProjectDevelopment(oldOwner, prefs)).toThrow()
  })

  it('persists a manually entered action, rejects external preview URLs and does not auto-run on mount', async () => {
    HTMLDialogElement.prototype.showModal ??= function () { this.open = true }
    const setup = render(<ProjectDevelopmentDialog projectId="shop" workdir="/shop" canWorktree onClose={vi.fn()} />)
    fireEvent.change(screen.getByLabelText(/验证|Verify/), { target: { value: 'npm test' } })
    const url = screen.getByLabelText(/预览地址|Preview URL/)
    fireEvent.change(url, { target: { value: 'https://example.org' } })
    fireEvent.click(screen.getByRole('button', { name: /保存|Save/ }))
    expect(await screen.findByRole('alert')).toBeTruthy()
    fireEvent.change(url, { target: { value: 'http://localhost:3000' } })
    fireEvent.click(screen.getByRole('button', { name: /保存|Save/ }))
    setup.unmount()
    const { result } = renderHook(() => useProjectDevelopment('shop'))
    expect(result.current?.previewUrl).toBe('http://localhost:3000')
    const onRun = vi.fn()
    render(<ProjectToolbar projectId="shop" root="/shop" prefs={result.current} zh onRun={onRun} pending={false} />)
    expect(onRun).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '验证' }))
    expect(onRun).toHaveBeenCalledWith('验证', 'npm test')
  })

  it('keeps repository selection on refresh and drops stale discovery from a previous project', async () => {
    let finish!: (paths: string[]) => void
    vi.mocked(dockApi.projectRepositories)
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
      .mockResolvedValue(['/shop/web', '/shop/packages/api'])
    const { result, rerender } = renderHook(({ path, thread }) => useProjectRepositories(path, true, thread),
      { initialProps: { path: '/old', thread: 'one' } })
    rerender({ path: '/shop', thread: 'one' })
    await waitFor(() => expect(result.current.repositories).toContain('/shop/web'))
    act(() => result.current.select('/shop/packages/api'))
    await act(async () => { finish(['/old/web']) })
    expect(result.current.selected).toBe('/shop/packages/api')
    expect(result.current.repositories).not.toContain('/old/web')
    act(() => result.current.select('/outside'))
    expect(result.current.selected).toBe('/shop/packages/api')
    rerender({ path: '/shop', thread: 'other' })
    expect(result.current.selected).toBe('/shop')
    expect(result.current.relative).toBeUndefined()
    rerender({ path: '/another', thread: 'other' })
    expect(result.current.selected).toBe('/another')
  })

  it('reuses cached repository discovery on the same live device session across remounts', async () => {
    const winSession = {}
    selectEnvironmentView('win', false, winSession)
    vi.mocked(dockApi.projectRepositories).mockReset().mockResolvedValue(['/repo/packages/app'])
    try {
      const first = renderHook(() => useProjectRepositories('/repo', true, 'conv-1'))
      await waitFor(() => expect(first.result.current.repositories).toContain('/repo/packages/app'))
      expect(dockApi.projectRepositories).toHaveBeenCalledTimes(1)
      first.unmount()

      selectEnvironmentView('mac', true, {})
      selectEnvironmentView('win', false, winSession)
      const back = renderHook(() => useProjectRepositories('/repo', true, 'conv-2'))
      expect(back.result.current.repositories).toContain('/repo/packages/app')
      await act(async () => {})
      expect(dockApi.projectRepositories).toHaveBeenCalledTimes(1)
      back.unmount()
    } finally {
      selectEnvironmentView('', true)
    }
  })
})
