import { describe, expect, it } from 'vitest'
import { LRUCache } from './lruCache'

describe('LRUCache', () => {
  it('stores, retrieves, checks membership, deletes, and clears entries while tracking size and bytes', () => {
    const cache = new LRUCache<string>(10, 1024)

    expect(cache.size).toBe(0)
    expect(cache.totalBytes).toBe(0)
    expect(cache.has('a')).toBe(false)
    expect(cache.get('a')).toBeUndefined()

    cache.set('a', 'alpha', 100)
    cache.set('b', '', 50)

    expect(cache.size).toBe(2)
    expect(cache.totalBytes).toBe(150)
    expect(cache.has('a')).toBe(true)
    expect(cache.get('a')).toBe('alpha')
    expect(cache.get('b')).toBe('')

    expect(cache.delete('a')).toBe(true)
    expect(cache.delete('a')).toBe(false)
    expect(cache.size).toBe(1)
    expect(cache.totalBytes).toBe(50)
    expect(cache.has('a')).toBe(false)

    cache.clear()
    expect(cache.size).toBe(0)
    expect(cache.totalBytes).toBe(0)
    expect(cache.has('b')).toBe(false)
  })

  it('evicts least-recently-used entries when maxEntries is exceeded and promotes on get (not has)', () => {
    const cache = new LRUCache<number>(2, 1024)
    cache.set('a', 1, 10)
    cache.set('b', 2, 10)

    // has() must not promote 'a'
    expect(cache.has('a')).toBe(true)
    cache.set('c', 3, 10)
    expect(cache.has('a')).toBe(false)
    expect(cache.has('b')).toBe(true)
    expect(cache.has('c')).toBe(true)

    // get() promotes 'b' so 'c' becomes the oldest entry
    expect(cache.get('b')).toBe(2)
    cache.set('d', 4, 10)
    expect(cache.has('c')).toBe(false)
    expect(cache.get('b')).toBe(2)
    expect(cache.get('d')).toBe(4)
    expect(cache.size).toBe(2)
    expect(cache.totalBytes).toBe(20)
  })

  it('evicts oldest entries until incoming item fits within maxMemoryBytes', () => {
    const cache = new LRUCache<string>(10, 100)
    cache.set('a', '1', 40)
    cache.set('b', '2', 40)
    cache.set('c', '3', 20)
    expect(cache.size).toBe(3)
    expect(cache.totalBytes).toBe(100)

    // Promote 'a' so eviction order is 'b', then 'c', then 'a'
    expect(cache.get('a')).toBe('1')

    // Adding 55 bytes requires freeing at least 55 bytes -> evicts 'b' (40) and 'c' (20)
    cache.set('d', '4', 55)
    expect(cache.has('b')).toBe(false)
    expect(cache.has('c')).toBe(false)
    expect(cache.has('a')).toBe(true)
    expect(cache.has('d')).toBe(true)
    expect(cache.size).toBe(2)
    expect(cache.totalBytes).toBe(95)
  })

  it('skips single items larger than maxMemoryBytes or maxEntryBytes without evicting existing entries', () => {
    const cache = new LRUCache<string>(10, 100, 60)
    cache.set('a', 'small', 40)
    cache.set('b', 'also-small', 40)

    // Exceeds maxEntryBytes (60) even though total budget is 100
    cache.set('too-big-entry', 'payload', 61)
    expect(cache.has('too-big-entry')).toBe(false)
    expect(cache.size).toBe(2)
    expect(cache.totalBytes).toBe(80)
    expect(cache.get('a')).toBe('small')
    expect(cache.get('b')).toBe('also-small')

    // Exceeds maxMemoryBytes (100)
    const defaultEntryBound = new LRUCache<string>(10, 100)
    defaultEntryBound.set('x', 'ok', 50)
    defaultEntryBound.set('huge', 'nope', 101)
    expect(defaultEntryBound.has('huge')).toBe(false)
    expect(defaultEntryBound.size).toBe(1)
    expect(defaultEntryBound.totalBytes).toBe(50)
  })

  it('updates totalBytes when overwriting an existing key and removes stale value if replacement is oversized', () => {
    const cache = new LRUCache<string>(3, 100)
    cache.set('a', 'v1', 30)
    cache.set('b', 'v2', 40)
    expect(cache.totalBytes).toBe(70)

    // Overwriting 'a' updates its size and promotes it
    cache.set('a', 'v1-bigger', 50)
    expect(cache.size).toBe(2)
    expect(cache.totalBytes).toBe(90)
    expect(cache.get('a')).toBe('v1-bigger')

    // Overwriting 'a' with an oversized item drops the stale entry instead of keeping 'v1-bigger'
    cache.set('a', 'too-large', 150)
    expect(cache.has('a')).toBe(false)
    expect(cache.size).toBe(1)
    expect(cache.totalBytes).toBe(40)
  })

  it('handles zero or invalid limits and byte sizes safely', () => {
    const zeroEntries = new LRUCache<string>(0, 100)
    zeroEntries.set('a', 'v', 10)
    expect(zeroEntries.size).toBe(0)
    expect(zeroEntries.totalBytes).toBe(0)

    const zeroBytes = new LRUCache<string>(5, 0)
    zeroBytes.set('a', 'v', 1)
    expect(zeroBytes.size).toBe(0)
    zeroBytes.set('zero', 'ok', 0)
    expect(zeroBytes.get('zero')).toBe('ok')

    const normal = new LRUCache<string>(5, 100)
    normal.set('nan', 'x', Number.NaN)
    normal.set('inf', 'x', Number.POSITIVE_INFINITY)
    expect(normal.size).toBe(0)

    normal.set('neg', 'clamped', -10)
    expect(normal.get('neg')).toBe('clamped')
    expect(normal.totalBytes).toBe(0)
  })
})
