export function bytes(value: number | null | undefined): string {
  if (value == null) return '—'
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  const power = value === 0 ? 0 : Math.min(Math.floor(Math.log(value) / Math.log(1024)), units.length - 1)
  const scaled = value / 1024 ** power
  return `${scaled.toLocaleString(undefined, { maximumFractionDigits: power === 0 ? 0 : 1 })} ${units[power]}`
}

export function dateTime(value?: number | string | null): string {
  if (value == null) return '—'
  return new Date(typeof value === 'number' ? value * 1000 : value).toLocaleString()
}
