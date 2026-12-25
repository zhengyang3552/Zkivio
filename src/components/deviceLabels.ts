// Short IDs lead duplicate names so even a truncated mobile label is distinct.
export function distinguish(items: { id: string; name: string }[]) {
  const byName = new Map<string, string[]>()
  for (const { id, name } of items) {
    const key = name.trim().toLowerCase()
    const ids = byName.get(key)
    if (ids) ids.push(id)
    else byName.set(key, [id])
  }
  return (id: string, name: string) => {
    const ids = byName.get(name.trim().toLowerCase())
    if (!ids || ids.length < 2) return name
    let size = 5
    while (size < id.length && ids.some(other => other !== id && other.slice(-size) === id.slice(-size))) size++
    return id.slice(-size) + ' · ' + name
  }
}

type Device = { target: { label: string; environmentId: string } }

export function deviceLabels(entries: readonly Device[]) {
  const label = distinguish(entries.map(({ target }) => ({ id: target.environmentId, name: target.label })))
  return ({ target }: Device) => label(target.environmentId, target.label)
}
