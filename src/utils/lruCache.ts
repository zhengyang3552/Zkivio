interface CacheEntry<T> {
  value: T
  bytes: number
}

function normalizeLimit(value: number): number {
  if (!Number.isFinite(value)) return value === Infinity ? Infinity : 0
  return Math.max(0, Math.floor(value))
}

/**
 * Pure in-memory LRU cache bounded by both entry count and approximate byte size.
 * Entries larger than `maxEntryBytes` (defaults to `maxMemoryBytes`) are skipped
 * so oversized payloads cannot thrash or bloat the cache.
 */
export class LRUCache<T> {
  private readonly entries = new Map<string, CacheEntry<T>>()
  private readonly maxEntries: number
  private readonly maxMemoryBytes: number
  private readonly maxEntryBytes: number
  private usedBytes = 0

  constructor(maxEntries: number, maxMemoryBytes: number, maxEntryBytes?: number) {
    this.maxEntries = normalizeLimit(maxEntries)
    this.maxMemoryBytes = normalizeLimit(maxMemoryBytes)
    this.maxEntryBytes = maxEntryBytes === undefined
      ? this.maxMemoryBytes
      : Math.min(this.maxMemoryBytes, normalizeLimit(maxEntryBytes))
  }

  get size(): number {
    return this.entries.size
  }

  get totalBytes(): number {
    return this.usedBytes
  }

  has(key: string): boolean {
    return this.entries.has(key)
  }

  get(key: string): T | undefined {
    const entry = this.entries.get(key)
    if (!entry) return undefined
    this.entries.delete(key)
    this.entries.set(key, entry)
    return entry.value
  }

  set(key: string, value: T, approximateBytes: number): void {
    const existing = this.entries.get(key)
    if (existing) {
      this.usedBytes -= existing.bytes
      this.entries.delete(key)
    }

    if (this.maxEntries <= 0 || !Number.isFinite(approximateBytes)) {
      return
    }

    const bytes = Math.max(0, approximateBytes)
    if (bytes > this.maxEntryBytes) {
      return
    }

    while (
      (this.entries.size >= this.maxEntries || this.usedBytes + bytes > this.maxMemoryBytes) &&
      this.entries.size > 0
    ) {
      const oldestKey = this.entries.keys().next().value
      if (oldestKey === undefined) break
      const oldest = this.entries.get(oldestKey)
      if (oldest) {
        this.usedBytes -= oldest.bytes
      }
      this.entries.delete(oldestKey)
    }

    this.entries.set(key, { value, bytes })
    this.usedBytes += bytes
  }

  delete(key: string): boolean {
    const existing = this.entries.get(key)
    if (!existing) return false
    this.usedBytes -= existing.bytes
    this.entries.delete(key)
    return true
  }

  clear(): void {
    this.entries.clear()
    this.usedBytes = 0
  }
}
