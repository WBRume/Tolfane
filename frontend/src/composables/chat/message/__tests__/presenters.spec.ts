import { describe, expect, it } from 'vitest'
import { formatMessageTime } from '../presenters'

describe('formatMessageTime', () => {
  const now = new Date(2026, 11, 24, 11, 46, 15) // 2026/12/24 11:46:15 (local)

  it('returns empty string for empty or invalid timestamps', () => {
    expect(formatMessageTime('', { now })).toBe('')
    expect(formatMessageTime('not-a-date', { now })).toBe('')
  })

  it('formats same-day messages with today prefix and zero-padded HH:MM:SS', () => {
    const morning = new Date(2026, 11, 24, 9, 5, 7).toISOString()
    expect(formatMessageTime(morning, { now })).toBe('今天 09:05:07')
    expect(formatMessageTime(morning, { now, todayLabel: 'Today' })).toBe('Today 09:05:07')

    const midnight = new Date(2026, 11, 24, 0, 0, 0).toISOString()
    expect(formatMessageTime(midnight, { now })).toBe('今天 00:00:00')
  })

  it('formats non-today messages as YYYY/MM/DD HH:MM:SS', () => {
    const yesterdayNight = new Date(2026, 11, 23, 23, 59, 59).toISOString()
    expect(formatMessageTime(yesterdayNight, { now })).toBe('2026/12/23 23:59:59')

    const earlierDate = new Date(2026, 2, 5, 8, 4, 9).toISOString()
    expect(formatMessageTime(earlierDate, { now })).toBe('2026/03/05 08:04:09')
  })
})
