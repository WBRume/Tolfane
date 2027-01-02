import { beforeEach, describe, expect, it, vi } from 'vitest'
import api from '@/utils/api'
import { getWorkspaceExecutionNodes } from '@/services/executionNodeApi'

vi.mock('@/utils/api', () => ({
  default: { get: vi.fn() },
}))

describe('executionNodeApi.getWorkspaceExecutionNodes', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(api.get).mockResolvedValue({ data: { items: [], total: 0, selectable_count: 0 } })
  })

  it('forwards an optional backend filter as a query parameter', async () => {
    await getWorkspaceExecutionNodes('dsh')
    expect(api.get).toHaveBeenCalledWith('/workspaces/execution-nodes', { params: { backend: 'dsh' } })
  })

  it('omits the backend query and supports an abort signal', async () => {
    const controller = new AbortController()
    await getWorkspaceExecutionNodes(undefined, controller.signal)
    expect(api.get).toHaveBeenCalledWith('/workspaces/execution-nodes', { signal: controller.signal })
    await getWorkspaceExecutionNodes()
    expect(api.get).toHaveBeenLastCalledWith('/workspaces/execution-nodes', undefined)
  })
})
