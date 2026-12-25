import { selectEnvironmentView } from '../api/environmentView'
import { describe, expect, it, vi } from 'vitest'
import { api, type ModelDatabaseSnapshot } from '../api/tauri'
import { startModelDatabaseSync, updateModelDatabase } from './modelDatabaseSync'
import { getModelDatabaseSnapshot, matchModel, resolveModelInfo, seedModelDatabase } from './modelMatching'

function data(revision: number, context: number): ModelDatabaseSnapshot {
  return { revision, version: `2026-10-13.${revision}`, database: {
    _meta: { schemaVersion: 1, version: `2026-10-13.${revision}` },
    'private-model': { contextWindow: 123 },
    'sample-2.1': { displayName: 'Sample', contextWindow: context, capabilities: { vision: true } },
  } }
}

describe('desktop model database synchronization', () => {
  it('keeps an event newer than the startup response and refreshes model matching without replacing user overrides', async () => {
    let listener!: (snapshot: ModelDatabaseSnapshot) => void
    let finish!: (snapshot: ModelDatabaseSnapshot) => void
    const stop = vi.fn()
    vi.spyOn(api, 'onModelDatabaseChanged').mockImplementation(async callback => { listener = callback; return stop })
    vi.spyOn(api, 'getModelDatabase').mockImplementation(() => new Promise(resolve => { finish = resolve }))
    const starting = startModelDatabaseSync()
    await vi.waitFor(() => expect(finish).toBeDefined())
    listener(data(2, 200))
    finish(data(1, 100))
    const dispose = await starting
    expect(matchModel('sample-2-1')?.contextWindow).toBe(200)
    expect(matchModel('private-model')?.contextWindow).toBe(123)
    expect(resolveModelInfo('sample-2.1', { 'sample-2.1': { contextWindow: 999 } }).contextWindow).toBe(999)
    const update = vi.spyOn(api, 'updateModelDatabase').mockResolvedValue(data(3, 300))
    await updateModelDatabase()
    listener(data(2, 200))
    expect(matchModel('sample-2.1')?.contextWindow).toBe(300)
    expect(getModelDatabaseSnapshot().version).toBe('2026-10-13.3')
    update.mockRejectedValueOnce(new Error('offline'))
    await expect(updateModelDatabase()).rejects.toThrow('offline')
    expect(matchModel('sample-2.1')?.contextWindow).toBe(300)
    dispose()
    expect(stop).toHaveBeenCalledOnce()
    vi.restoreAllMocks()
  })

  it('ignores the bundled catalog once the backend catalog has arrived', () => {
    // The previous case left the backend catalog at revision 3.
    seedModelDatabase({ _meta: { version: 'bundled' }, 'sample-2.1': { contextWindow: 1 } })
    expect(matchModel('sample-2.1')?.contextWindow).toBe(300)
    expect(getModelDatabaseSnapshot().version).toBe('2026-10-13.3')
  })
})

it('accepts a lower revision from a new device and ignores a late previous device catalog', async () => {
  let finish!: (value: ModelDatabaseSnapshot) => void
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  vi.spyOn(api, 'getModelDatabase')
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    .mockResolvedValueOnce(data(1, 450))
  const start = startModelDatabaseSync()
  await vi.waitFor(() => expect(finish).toBeDefined())
  vi.useFakeTimers()
  selectEnvironmentView('win', false, {})
  finish(data(80, 100))
  const dispose = await start
  try {
    await vi.advanceTimersByTimeAsync(12_000)
    expect(matchModel('sample-2.1')?.contextWindow).toBe(450)
  } finally {
    dispose()
    vi.useRealTimers()
    selectEnvironmentView('', true)
    vi.restoreAllMocks()
  }
})

it('allows leaving an offline remote startup route for a working local device', async () => {
  selectEnvironmentView('offline', false, {})
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  vi.spyOn(api, 'getModelDatabase').mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce(data(2, 990))
  const stop = await startModelDatabaseSync()
  try {
    selectEnvironmentView('', true)
    await vi.waitFor(() => expect(matchModel('sample-2.1')?.contextWindow).toBe(990))
  } finally {
    stop()
    vi.restoreAllMocks()
  }
})

it('restores the connected host catalog on a warm return without re-downloading it', async () => {
  const win = {}
  const mac = {}
  selectEnvironmentView('mac', true, mac)
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  const get = vi.spyOn(api, 'getModelDatabase')
    .mockResolvedValueOnce(data(80, 123))
    .mockResolvedValueOnce(data(1, 999))
    .mockResolvedValueOnce(data(1, 456))
  const dispose = await startModelDatabaseSync()
  try {
    vi.useFakeTimers()
    selectEnvironmentView('win', false, win)
    expect(get).toHaveBeenCalledTimes(1)
    selectEnvironmentView('mac', true, mac)
    await vi.advanceTimersByTimeAsync(12_000)
    expect(get).toHaveBeenCalledTimes(1)
    selectEnvironmentView('win', false, win)
    await vi.advanceTimersByTimeAsync(12_000)
    await vi.waitFor(() => expect(matchModel('sample-2.1')?.contextWindow).toBe(999))
    selectEnvironmentView('mac', true, mac)
    expect(matchModel('sample-2.1')?.contextWindow).toBe(123)
    expect(get).toHaveBeenCalledTimes(2)
    selectEnvironmentView('mac', true, {})
    await vi.waitFor(() => expect(matchModel('sample-2.1')?.contextWindow).toBe(456))
    expect(get).toHaveBeenCalledTimes(3)
  } finally {
    dispose()
    vi.useRealTimers()
    selectEnvironmentView('', true)
    vi.restoreAllMocks()
  }
})

it('dispatches only one catalog when a restoring remote editor obtains its session', async () => {
  vi.useFakeTimers()
  selectEnvironmentView('reconnecting')
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  const get = vi.spyOn(api, 'getModelDatabase').mockResolvedValue(data(90, 333))
  const stop = await startModelDatabaseSync()
  try {
    selectEnvironmentView('reconnecting', false, {})
    await vi.advanceTimersByTimeAsync(30_000)
    expect(get).toHaveBeenCalledOnce()
    expect(matchModel('sample-2.1')?.contextWindow).toBe(333)
  } finally {
    stop()
    selectEnvironmentView('', true)
    vi.useRealTimers()
    vi.restoreAllMocks()
  }
})

it('opens a remote editor before its model database arrives', async () => {
  selectEnvironmentView('win', false, {})
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  let finish!: (snapshot: ModelDatabaseSnapshot) => void
  vi.spyOn(api, 'getModelDatabase').mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
  const stop = await startModelDatabaseSync()
  try {
    finish(data(100, 321))
    await vi.waitFor(() => expect(matchModel('sample-2.1')?.contextWindow).toBe(321))
  } finally {
    stop()
    selectEnvironmentView('', true)
    vi.restoreAllMocks()
  }
})

it('revalidates a parked catalog by snapshot id only on the same connection', async () => {
  vi.useFakeTimers()
  const win = {}
  const mac = {}
  const catalog = { ...data(0, 450), snapshotId: 'win-snapshot' }
  selectEnvironmentView('mac', true, mac)
  vi.spyOn(api, 'onModelDatabaseChanged').mockResolvedValue(() => {})
  const get = vi.spyOn(api, 'getModelDatabase')
    .mockResolvedValueOnce(data(9, 100))
    .mockResolvedValueOnce(catalog)
    .mockResolvedValueOnce(null)
    .mockResolvedValueOnce(data(0, 800))
  const stop = await startModelDatabaseSync()
  try {
    selectEnvironmentView('win', false, win)
    await vi.advanceTimersByTimeAsync(8_000)
    expect(getModelDatabaseSnapshot()).toBe(catalog)
    selectEnvironmentView('mac', true, mac)
    await vi.advanceTimersByTimeAsync(51_000)
    selectEnvironmentView('win', false, win)
    await vi.advanceTimersByTimeAsync(9_000)
    expect(get).toHaveBeenLastCalledWith('win-snapshot')
    expect(getModelDatabaseSnapshot()).toBe(catalog)
    selectEnvironmentView('win', false, {})
    await vi.advanceTimersByTimeAsync(8_000)
    expect(get.mock.calls.at(-1)?.[0]).toBeUndefined()
    expect(matchModel('sample-2.1')?.contextWindow).toBe(800)
  } finally {
    stop()
    vi.useRealTimers()
    selectEnvironmentView('', true)
    vi.restoreAllMocks()
  }
})
