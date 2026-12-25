import { describe, expect, it } from 'vitest'
import {
  isChatWindowRole,
  isLightweightWindowRole,
  needsDesktopEnvironmentRuntime,
  resolveWindowRole,
  resolveWindowRoutePath,
} from './windowRole'

describe('windowRole', () => {
  it('defaults empty hash and unknown paths to translator (lightweight)', () => {
    expect(resolveWindowRole({ search: '', hash: '' })).toBe('translator')
    expect(resolveWindowRole({ search: '', hash: '#' })).toBe('translator')
    expect(resolveWindowRole({ search: '', hash: '#translator' })).toBe('translator')
    expect(resolveWindowRole({ search: '', hash: '#translator?source=hotkey' })).toBe('translator')
    expect(resolveWindowRole({ search: '?mode=translator', hash: '#chat' })).toBe('translator')
    expect(resolveWindowRole({ search: '', hash: '#unknown' })).toBe('translator')

    expect(isLightweightWindowRole('translator')).toBe(true)
    expect(isChatWindowRole('translator')).toBe(false)
    expect(needsDesktopEnvironmentRuntime('translator')).toBe(false)
  })

  it('recognizes lens from both hash and ?mode= query parameter', () => {
    expect(resolveWindowRole({ search: '', hash: '#lens' })).toBe('lens')
    expect(resolveWindowRole({ search: '', hash: '#lens?mode=translate' })).toBe('lens')
    expect(resolveWindowRole({ search: '?mode=lens', hash: '' })).toBe('lens')

    expect(isLightweightWindowRole('lens')).toBe(true)
    expect(isChatWindowRole('lens')).toBe(false)
    expect(needsDesktopEnvironmentRuntime('lens')).toBe(false)
  })

  it('recognizes chat and chat subroutes from hash and ?mode=', () => {
    expect(resolveWindowRole({ search: '', hash: '#chat' })).toBe('chat')
    expect(resolveWindowRole({ search: '', hash: '#chat/conv_123?panel=files' })).toBe('chat')
    expect(resolveWindowRole({ search: '', hash: '#chat/settings?tab=general' })).toBe('chat')
    expect(resolveWindowRole({ search: '?mode=chat', hash: '' })).toBe('chat')
    expect(resolveWindowRole({ search: '?env=remote-1', hash: '#chat/notes/note-1' })).toBe('chat')

    expect(isLightweightWindowRole('chat')).toBe(false)
    expect(isChatWindowRole('chat')).toBe(true)
    expect(needsDesktopEnvironmentRuntime('chat')).toBe(true)
  })

  it('recognizes chat-popout separately from main chat', () => {
    expect(resolveWindowRole({ search: '', hash: '#chat/popout/conv_abc' })).toBe('chat-popout')
    expect(resolveWindowRole({ search: '', hash: '#chat/popout/conv_abc?foo=1' })).toBe('chat-popout')
    expect(resolveWindowRole({ search: '?mode=chat-popout', hash: '' })).toBe('chat-popout')
    expect(resolveWindowRole({ search: '?mode=chat/popout/conv_abc', hash: '' })).toBe('chat-popout')

    expect(isLightweightWindowRole('chat-popout')).toBe(false)
    expect(isChatWindowRole('chat-popout')).toBe(true)
    expect(needsDesktopEnvironmentRuntime('chat-popout')).toBe(true)
  })

  it('treats remote-standby as non-lightweight desktop environment-runtime window', () => {
    expect(resolveWindowRole({ search: '', hash: '#remote-standby' })).toBe('remote-standby')
    expect(resolveWindowRole({ search: '?mode=remote-standby', hash: '' })).toBe('remote-standby')

    expect(isLightweightWindowRole('remote-standby')).toBe(false)
    expect(isChatWindowRole('remote-standby')).toBe(false)
    expect(needsDesktopEnvironmentRuntime('remote-standby')).toBe(true)
  })

  it('normalizes route paths consistently across ?mode= and hash queries', () => {
    expect(resolveWindowRoutePath({ search: '?mode=%23chat/settings?tab=theme', hash: '#translator' })).toBe('chat/settings')
    expect(resolveWindowRoutePath({ search: '', hash: '#lens?mode=chat' })).toBe('lens')
  })
})
