import { afterEach, describe, expect, it, vi } from 'vitest'
import { effectScope, nextTick, shallowRef } from 'vue'
import { flushPromises } from '@vue/test-utils'
import { collaborationFileKey } from '../compare'
import { useParallelReview } from '../useParallelReview'
import type { CollaborationReviewDiff } from '@/types/collaboration'

const parallelFiles = vi.hoisted(() => vi.fn())
vi.mock('@/services/collaborationApi', () => ({ collaborationApi: () => ({ parallelFiles }) }))

const file = { path: 'price.py', task_repository_id: 'api' }
const result = { items: [{ ...file, peer_id: 'b', peer_snapshot_id: 'v1', name: 'Coupons', same_base: true }], revision: 'r1' }
function setup() {
  const cut = shallowRef<CollaborationReviewDiff | null>(null)
  const selected = shallowRef(collaborationFileKey('api', file.path))
  const scope = effectScope()
  const review = scope.run(() => useParallelReview(() => ({ workspaceId: 'w', taskId: 'a' }), () => cut.value, () => selected.value))!
  const show = (id: string, enabled = true) => {
    cut.value = { files: [file], parallel_review: enabled, cloud_snapshot_id: id } as CollaborationReviewDiff
    return nextTick()
  }
  return { review, cut, selected, scope, show }
}
afterEach(() => { vi.useRealTimers(); parallelFiles.mockReset() })

describe('parallel review', () => {
  it('ignores late results after closing and makes no requests for legacy reviews', async () => {
    const { show, scope, cut, review } = setup()
    await show('a', false)
    expect(parallelFiles).not.toHaveBeenCalled()
    let resolve!: (value: typeof result) => void
    parallelFiles.mockReturnValueOnce(new Promise(done => { resolve = done }))
    await show('a')
    cut.value = null
    await nextTick()
    expect(parallelFiles.mock.calls[0]![1].aborted).toBe(true)
    resolve(result)
    await flushPromises()
    expect(review.peers.value).toEqual([])
    scope.stop()
  })

  it('keys by repository and path and retires an open comparison on withdrawal', async () => {
    vi.useFakeTimers()
    const { show, scope, review, selected } = setup()
    parallelFiles.mockResolvedValueOnce(result).mockResolvedValueOnce({ unchanged: true }).mockResolvedValueOnce({ items: [] })
    await show('a')
    await nextTick()
    expect(review.peers.value).toEqual(result.items)
    review.opened.value = true
    selected.value = collaborationFileKey('web', file.path)
    expect(review.peers.value).toEqual([])
    expect(review.opened.value).toBe(false)
    selected.value = collaborationFileKey('api', file.path)
    review.opened.value = true
    await vi.advanceTimersByTimeAsync(20000)
    expect(parallelFiles).toHaveBeenLastCalledWith('a', expect.anything(), 'r1')
    expect(review.opened.value).toBe(true)
    await vi.advanceTimersByTimeAsync(20000)
    expect(review.opened.value).toBe(false)
    scope.stop()
    expect(vi.getTimerCount()).toBe(0)
  })
})
