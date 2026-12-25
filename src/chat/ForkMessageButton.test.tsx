import { describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { ForkMessageButton } from './ForkMessageButton'
import { ForkWorktreeContext } from './forkWorktreeContext'

describe('ForkMessageButton', () => {
  it('forks immediately in one click when no Git worktree context is present', async () => {
    const user = userEvent.setup()
    const onFork = vi.fn()
    render(<ForkMessageButton onFork={onFork} />)

    await user.click(screen.getByRole('button', { name: '建分支' }))
    expect(onFork).toHaveBeenCalledTimes(1)
    expect(onFork).toHaveBeenCalledWith()
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
  })

  it('opens a two-option menu for Git projects and passes createWorktree choice', async () => {
    const user = userEvent.setup()
    const onFork = vi.fn()
    render(
      <ForkWorktreeContext.Provider value={{ dirty: false, repository: 'packages/app' }}>
        <ForkMessageButton onFork={onFork} />
      </ForkWorktreeContext.Provider>,
    )

    const trigger = screen.getByRole('button', { name: '建分支' })
    expect(trigger).toHaveAttribute('aria-haspopup', 'menu')
    await user.click(trigger)

    expect(screen.getByRole('menu')).toBeInTheDocument()
    expect(screen.queryByText(/不含当前未提交改动/)).not.toBeInTheDocument()

    await user.click(screen.getByRole('menuitem', { name: /建分支并新建工作树/ }))
    expect(onFork).toHaveBeenCalledWith({
      createWorktree: true,
      worktreeRepository: 'packages/app',
    })
  })

  it('allows sharing the current workspace and warns when uncommitted edits exist', async () => {
    const user = userEvent.setup()
    const onFork = vi.fn()
    render(
      <ForkWorktreeContext.Provider value={{ dirty: true, repository: null }}>
        <ForkMessageButton onFork={onFork} />
      </ForkWorktreeContext.Provider>,
    )

    await user.click(screen.getByRole('button', { name: '建分支' }))
    expect(screen.getByText(/不含当前未提交改动/)).toBeInTheDocument()

    await user.click(screen.getByRole('menuitem', { name: /直接建分支/ }))
    expect(onFork).toHaveBeenCalledWith({ createWorktree: false })
  })
})
