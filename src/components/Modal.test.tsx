import { fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useState } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { Modal } from './Modal'
import { pushEscapeHandler } from './escapeStack'
import { Select, TextArea } from '../settings/components'

describe('Modal', () => {
  it('renders native dialog with aria-modal, traps Tab focus, and restores previous focus on close', async () => {
    const user = userEvent.setup()
    function Harness() {
      const [open, setOpen] = useState(false)
      return (
        <>
          <button type="button" onClick={() => setOpen(true)}>Open modal</button>
          <Modal open={open} onClose={() => setOpen(false)} ariaLabel="Test modal">
            <button type="button">First</button>
            <button type="button">Last</button>
          </Modal>
        </>
      )
    }

    render(<Harness />)
    const opener = screen.getByRole('button', { name: 'Open modal' })
    await user.click(opener)

    const dialog = screen.getByRole('dialog', { name: 'Test modal' })
    expect(dialog.tagName).toBe('DIALOG')
    expect(dialog).toHaveAttribute('aria-modal', 'true')
    const first = screen.getByRole('button', { name: 'First' })
    const last = screen.getByRole('button', { name: 'Last' })
    expect(first).toHaveFocus()

    last.focus()
    await user.tab()
    expect(first).toHaveFocus()
    await user.tab({ shift: true })
    expect(last).toHaveFocus()

    await user.keyboard('{Escape}')
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(opener).toHaveFocus()
  })

  it('closes only an open Select menu on Escape (keydown or dialog cancel), keeping the Modal open', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    render(
      <Modal open onClose={onClose} ariaLabel="Select host">
        <Select
          ariaLabel="Choice"
          value="a"
          onChange={() => undefined}
          options={[
            { value: 'a', label: 'Alpha' },
            { value: 'b', label: 'Beta' },
          ]}
        />
      </Modal>,
    )

    const trigger = screen.getByRole('button', { name: 'Choice' })
    await user.click(trigger)
    expect(screen.getByRole('listbox')).toBeInTheDocument()

    // First Escape closes only the Select menu (even if browser also dispatches dialog cancel synchronously)
    const option = screen.getByRole('option', { name: 'Alpha' })
    const dialog = screen.getByRole('dialog', { name: 'Select host' })
    fireEvent.keyDown(option, { key: 'Escape' })
    fireEvent(dialog, new Event('cancel', { cancelable: true }))
    expect(screen.queryByRole('listbox')).toBeNull()
    expect(onClose).not.toHaveBeenCalled()

    // Second Escape closes the Modal itself
    await user.keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('closes only an open TextArea context menu on Escape without closing the Modal', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    render(
      <Modal open onClose={onClose} ariaLabel="Editor modal">
        <TextArea aria-label="Prompt" value="hello" onChange={() => undefined} />
      </Modal>,
    )

    const field = screen.getByRole('textbox', { name: 'Prompt' })
    fireEvent.contextMenu(field, { clientX: 20, clientY: 20 })
    const menu = screen.getByRole('menu')
    expect(menu).toHaveAttribute('data-own-escape')

    // Direct cancel event on dialog while context menu is open closes ONLY the menu
    const dialog = screen.getByRole('dialog', { name: 'Editor modal' })
    fireEvent(dialog, new Event('cancel', { cancelable: true }))
    expect(screen.queryByRole('menu')).toBeNull()
    expect(onClose).not.toHaveBeenCalled()

    // Next Escape closes the modal
    await user.keyboard('{Escape}')
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('closes only a custom escapeStack overlay on dialog cancel, not the Modal', () => {
    const onClose = vi.fn()
    render(
      <Modal open onClose={onClose} ariaLabel="Overlay host">
        <button type="button">Body</button>
      </Modal>,
    )

    const innerClose = vi.fn()
    const pop = pushEscapeHandler(innerClose)
    const dialog = screen.getByRole('dialog', { name: 'Overlay host' })
    fireEvent(dialog, new Event('cancel', { cancelable: true }))
    expect(innerClose).toHaveBeenCalledTimes(1)
    expect(onClose).not.toHaveBeenCalled()

    pop()
    fireEvent(dialog, new Event('cancel', { cancelable: true }))
    expect(onClose).toHaveBeenCalledTimes(1)
  })
})
