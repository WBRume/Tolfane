import { beforeEach, describe, expect, it, vi } from 'vitest'
import { effectScope } from 'vue'
import { useExecutionNodes } from '@/composables/useExecutionNodes'
import {
  makeConnectionTestResult,
  makeCustomWebhostAgentHealth,
  makeCustomWebhostNode,
  makeCustomWebhostSchema,
  makeOpencodeNode,
} from '@/components/ops-nodes/__tests__/fixtures'

const api = vi.hoisted(() => ({
  listExecutionNodes: vi.fn(),
  testExecutionNodeConnection: vi.fn(),
  updateExecutionNodeStatus: vi.fn(),
  deleteExecutionNode: vi.fn(),
}))

vi.mock('@/services/executionNodeApi', () => api)

describe('useExecutionNodes', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('stores agent_schemas from the list response and resets them on clear', async () => {
    const schema = makeCustomWebhostSchema()
    api.listExecutionNodes.mockResolvedValue({
      items: [makeOpencodeNode()],
      total: 1,
      agent_schemas: [schema],
    })
    const scope = effectScope()
    const state = scope.run(() => useExecutionNodes())!
    await state.load()
    expect(state.agentSchemas.value).toEqual([schema])
    expect(state.items.value).toHaveLength(1)

    state.clear()
    expect(state.agentSchemas.value).toEqual([])
    expect(state.items.value).toEqual([])
    scope.stop()
  })

  it('preserves per-backend details when applying a connectivity test result', async () => {
    api.listExecutionNodes.mockResolvedValue({
      items: [makeCustomWebhostNode()],
      total: 1,
      agent_schemas: [makeCustomWebhostSchema()],
    })
    api.testExecutionNodeConnection.mockResolvedValue(makeConnectionTestResult({
      node_id: 'node-custom',
      agents: {
        'custom-webhost': makeCustomWebhostAgentHealth({ details: { region: 'eu-west', has_token: true } }),
      },
    }))
    const scope = effectScope()
    const state = scope.run(() => useExecutionNodes())!
    await state.load()
    await state.testNode(state.items.value[0]!)
    expect(state.items.value[0]?.health.agents['custom-webhost']?.details).toEqual({
      region: 'eu-west',
      has_token: true,
    })
    scope.stop()
  })
})
