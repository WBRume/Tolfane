import { expect, it, vi } from 'vitest'
import api from '@/utils/api'
import { collaborationApi } from '../collaborationApi'

vi.mock('@/utils/api', () => ({ default: { post: vi.fn() } }))

it('uses the content timeout for a one-time download while keeping the default timeout for renewals', async () => {
  vi.mocked(api.post).mockResolvedValue({ data: {} })
  const client = collaborationApi('workspace', 'task')
  const endpoint = '/workspaces/workspace/tasks/task/collaboration'
  const payload = { base_snapshot_id: null }
  await client.post('latest-snapshot', payload)
  await client.post('lease', { lease_epoch: 1 })
  expect(api.post).toHaveBeenNthCalledWith(1, `${endpoint}/latest-snapshot`, payload, { timeout: 120_000 })
  expect(api.post).toHaveBeenNthCalledWith(2, `${endpoint}/lease`, { lease_epoch: 1 }, undefined)
})
