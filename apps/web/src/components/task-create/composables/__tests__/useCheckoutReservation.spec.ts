import { effectScope, nextTick, ref } from 'vue'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { useCheckoutReservation } from '../useCheckoutReservation'

const mocks = vi.hoisted(() => ({ execute: vi.fn(), get: vi.fn() }))
vi.mock('@/utils/api', () => ({ default: { get: mocks.get } }))
vi.mock('@/utils/runtime', () => ({ getDesktopApi: () => ({ collaboration: { execute: mocks.execute } }) }))
vi.mock('@/composables/localRepoPreferences', () => ({
  readRepoPreferences: () => [],
  loadLocalRepoMapping: async () => ({ local_path: 'G:/example' }),
}))

function setup(head?: string) {
  vi.useFakeTimers()
  mocks.execute.mockResolvedValue({ ticket: 'unique' })
  mocks.get.mockResolvedValue({ data: { branch_heads: { main: 'abc' } } })
  const user = ref('A')
  const scope = effectScope()
  const reservation = scope.run(() => useCheckoutReservation(() => ({
    user: user.value, head, workspace: 'ws', branch: 'main', repo: { id: 'r', repo_name: 'example', repo_url: 'url' },
  })))!
  return { scope, user, reservation }
}
afterEach(() => { vi.useRealTimers(); vi.clearAllMocks() })
describe('one checkout per opt-in', () => {
  it('does no I/O before opt-in and transfers a pending reservation across dialog disposal', async () => {
    const { scope, reservation } = setup()
    await vi.advanceTimersByTimeAsync(1000)
    expect(mocks.get).not.toHaveBeenCalled()
    reservation.setEnabled(true)
    await vi.advanceTimersByTimeAsync(300)
    const item = reservation.transfer()!
    scope.stop()
    expect(await item.take([{ repository_id: 'r', base_commit_sha: 'abc', branch_name: 'main' }])).toBe('unique')
    item.dispose()
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.execute.mock.calls.map(([p]) => p.kind)).toEqual(['reserve_checkout', 'discard_reservation'])
  })
  it('submits immediately without starting a redundant speculative checkout', async () => {
    const { scope, reservation } = setup()
    reservation.setEnabled(true)
    await nextTick()
    reservation.submitting()
    await vi.advanceTimersByTimeAsync(1000)
    const item = reservation.transfer()!
    expect(await item.take([{ repository_id: 'r', base_commit_sha: 'abc', branch_name: 'main' }])).toBeUndefined()
    expect(mocks.get).not.toHaveBeenCalled()
    expect(mocks.execute).not.toHaveBeenCalled()
    scope.stop()
  })
  it('starts a known branch in parallel on immediate submit and checks the final server pin', async () => {
    const head = 'a'.repeat(40), { scope, reservation } = setup(head)
    reservation.setEnabled(true)
    await nextTick()
    reservation.submitting()
    await vi.advanceTimersByTimeAsync(1)
    const item = reservation.transfer()!
    scope.stop()
    expect(mocks.get).not.toHaveBeenCalled()
    expect(mocks.execute).toHaveBeenCalledTimes(1)
    expect(await item.take([{ repository_id: 'r', base_commit_sha: head, branch_name: 'main' }])).toBe('unique')
    item.dispose()
  })
  it('discards the previous owner and rejects a moved tip', async () => {
    const { scope, user, reservation } = setup()
    reservation.setEnabled(true)
    await vi.advanceTimersByTimeAsync(300)
    user.value = 'B'
    await nextTick()
    await vi.advanceTimersByTimeAsync(300)
    const item = reservation.transfer()!
    expect(await item.take([{ repository_id: 'r', base_commit_sha: 'new', branch_name: 'main' }])).toBeUndefined()
    await vi.advanceTimersByTimeAsync(1)
    expect(mocks.execute.mock.calls.map(([p]) => p.kind)).toEqual(['reserve_checkout', 'discard_reservation', 'reserve_checkout', 'discard_reservation'])
    scope.stop()
  })
})
